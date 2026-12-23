{
  // A JavaScript tracer for `debug_traceCall`. It counts what each call frame of the traced call
  // executes: the frame itself, the edges of its JUMPIs, its storage reads and its calls, and it
  // collects every KECCAK256 with its input. A record names its frame by `code`, the address
  // whose bytecode runs, and `key`, the first four bytes of the frame's input (`empty` for no
  // input), so a `pc` is an offset into that address's runtime bytecode.

  // The open call frames, the executing one last. Each holds `code`, `storage` (the account
  // whose storage the frame uses), `key`, `initcode` (the frame runs the initcode of a CREATE or
  // CREATE2) and `counted` (the frame is in `frames`).
  stack: [],
  // The memory range and depth of the KECCAK256 the previous step started, until the next step
  // reads its result.
  hashing: null,
  // The records, each under an id made of its fields, with the `count` of its executions.
  frames: {},
  edges: {},
  reads: {},
  calls: {},
  // The KECCAK256 results, by input.
  hashes: {},

  zeros: "0000000000000000000000000000000000000000000000000000000000000000",

  // A stack word as a number, for memory offsets and sizes.
  number: function(value) {
    return parseInt(value.toString(16), 16);
  },

  // The low `bytes` bytes of a stack word as hex.
  word: function(value, bytes) {
    var hex = this.zeros + value.toString(16);
    return "0x" + hex.slice(hex.length - 2 * bytes);
  },

  // The entry key of a frame whose input is `input`: its first four bytes, all of a shorter
  // input, or `empty`.
  key: function(input) {
    return input.length == 0 ? "empty" : toHex(input.subarray(0, 4));
  },

  // Counts one execution of `record` under `id`.
  count: function(records, id, record) {
    var counted = records[id];
    if (counted === undefined) {
      record.count = 1;
      records[id] = record;
    } else {
      counted.count++;
    }
  },

  // The records of `records` as a list.
  list: function(records) {
    var out = [];
    for (var id in records) {
      out.push(records[id]);
    }
    return out;
  },

  // `enter` runs when a CALL, STATICCALL, DELEGATECALL, CALLCODE, CREATE or CREATE2 opens a
  // frame below the top one, before the frame's first opcode. Under DELEGATECALL and CALLCODE
  // `getTo` is the address whose code runs, and the storage stays the calling frame's.
  enter: function(frame) {
    var type = frame.getType();
    var to = toHex(frame.getTo());
    var borrowsStorage = type == "DELEGATECALL" || type == "CALLCODE";
    this.stack.push({
      code: to,
      storage: borrowsStorage ? this.stack[this.stack.length - 1].storage : to,
      key: this.key(frame.getInput()),
      initcode: type == "CREATE" || type == "CREATE2",
      counted: false
    });
  },

  // `exit` runs when the frame `enter` opened ends, after its last opcode.
  exit: function(result) {
    this.stack.pop();
  },

  // `step` runs before each opcode executes. The first step of a trace belongs to the top
  // frame, which no `enter` announces: its code and its storage are the transaction's `to`.
  step: function(log, db) {
    if (this.hashing !== null) {
      // A KECCAK256 that succeeded is followed by a step of the same frame, with the hash on
      // top of the stack and the memory grown to cover the input.
      var hashing = this.hashing;
      this.hashing = null;
      if (log.getDepth() == hashing.depth) {
        var hashed = hashing.size == 0
          ? "0x"
          : toHex(log.memory.slice(hashing.offset, hashing.offset + hashing.size));
        this.hashes[hashed] = { hash: this.word(log.stack.peek(0), 32), input: hashed };
      }
    }
    if (this.stack.length == 0) {
      var top = toHex(log.contract.getAddress());
      this.stack.push({
        code: top,
        storage: top,
        key: this.key(log.contract.getInput()),
        initcode: false,
        counted: false
      });
    }
    var frame = this.stack[this.stack.length - 1];
    // Initcode is not the runtime bytecode of any address, so its opcodes are left out; the
    // frames it calls are recorded like any other.
    if (frame.initcode) {
      return;
    }
    if (!frame.counted) {
      frame.counted = true;
      this.count(this.frames, frame.code + frame.key, { code: frame.code, key: frame.key });
    }
    var op = log.op.toNumber();
    if (op == 0x57) {
      // JUMPI: the destination is on top of the stack and the condition below it; a non-zero
      // condition takes the jump.
      var edge = log.stack.peek(1).toString(16) == "0" ? "fallthrough" : "taken";
      var jumpi = log.getPC();
      this.count(this.edges, frame.code + frame.key + jumpi + edge, {
        code: frame.code, key: frame.key, pc: jumpi, edge: edge
      });
    } else if (op == 0x54 || op == 0x5c) {
      // SLOAD and TLOAD: the slot is on top of the stack.
      var load = op == 0x54 ? "SLOAD" : "TLOAD";
      var slot = this.word(log.stack.peek(0), 32);
      var read = log.getPC();
      this.count(this.reads, frame.code + frame.storage + frame.key + read + load + slot, {
        code: frame.code, storage: frame.storage, key: frame.key, pc: read, op: load, slot: slot
      });
    } else if (op == 0xf1 || op == 0xf2 || op == 0xf4 || op == 0xfa) {
      // CALL and CALLCODE take gas, target, value, input offset and input size; DELEGATECALL
      // and STATICCALL take no value. The selector is the entry key of the frame the call
      // opens, read from memory, where bytes past the current length are zero.
      var kind = op == 0xf1 ? "CALL" : op == 0xf2 ? "CALLCODE" : op == 0xf4 ? "DELEGATECALL" : "STATICCALL";
      var operand = op == 0xf1 || op == 0xf2 ? 3 : 2;
      var offset = this.number(log.stack.peek(operand));
      var wanted = Math.min(this.number(log.stack.peek(operand + 1)), 4);
      var stored = Math.max(0, Math.min(wanted, log.memory.length() - offset));
      var selector = "empty";
      if (wanted > 0) {
        selector = (stored == 0 ? "0x" : toHex(log.memory.slice(offset, offset + stored))) +
          this.zeros.slice(0, 2 * (wanted - stored));
      }
      var target = this.word(log.stack.peek(1), 20);
      var call = log.getPC();
      this.count(this.calls, frame.code + frame.key + call + kind + target + selector, {
        code: frame.code, key: frame.key, pc: call, op: kind, target: target, selector: selector
      });
    } else if (op == 0x20) {
      // KECCAK256: the input's memory offset is on top of the stack and its size below it.
      this.hashing = {
        offset: this.number(log.stack.peek(0)),
        size: this.number(log.stack.peek(1)),
        depth: log.getDepth()
      };
    }
  },

  // `fault` runs when an opcode fails. A failed KECCAK256 leaves no result to read.
  fault: function(log, db) {
    this.hashing = null;
  },

  // `result` runs once when the traced call has ended, and returns the records.
  result: function(ctx, db) {
    return {
      frames: this.list(this.frames),
      edges: this.list(this.edges),
      reads: this.list(this.reads),
      calls: this.list(this.calls),
      hashes: this.list(this.hashes)
    };
  }
}
