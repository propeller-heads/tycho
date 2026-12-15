"""Capture the BSC parent state with Python 3 and pycryptodome. Pass the RPC URL as BSC_RPC."""
import json
import os
import sys
import urllib.request

from Crypto.Hash import keccak

CORE = '00008a130e1a6b9195c17818cacf5d9990aa1b99'
ROUTER = 'ee7ece626064bda1c6afdb8a281afe44eabd3242'
CASH = '55d398326f99059ff775485246999027b3197955'
BASES = ['ee' * 20, '02fca66c1d1afb4e2a7884261eb00f63598a7436',
         '7130d2a12b9bcbfae4f2634d864a1ee1ce3ead9c']


def digest(data):
    return int.from_bytes(keccak.new(digest_bits=256, data=data).digest(), 'big')


def word(value):
    return value.to_bytes(32, 'big')


def namespace(name):
    return digest(word(digest(('lunarbase.storage.' + name).encode()) - 1)) & ~255


def mapping(slot, key):
    return digest(word(int(key, 16) if isinstance(key, str) else key) + word(slot))


def rpc(calls):
    request = [{'jsonrpc': '2.0', 'id': i, 'method': method, 'params': args}
               for i, (method, args) in enumerate(calls)]
    req = urllib.request.Request(os.environ['BSC_RPC'], json.dumps(request).encode(),
                                 {'Content-Type': 'application/json', 'User-Agent': 'tycho'})
    with urllib.request.urlopen(req, timeout=30) as response:
        replies = json.load(response)
    replies.sort(key=lambda reply: reply['id'])
    for i, reply in enumerate(replies):
        if 'error' in reply:
            raise ValueError(reply['error'])
        assert reply['id'] == i
    assert len(replies) == len(request)
    return [reply['result'] for reply in replies]


def capture():
    block = hex(int(sys.argv[1])) if len(sys.argv) > 1 else rpc([('eth_blockNumber', [])])[0]
    header = ('eth_getBlockByNumber', [block, False])
    parent = rpc([header])[0]
    lanes, partners = namespace('lanes'), namespace('partners')
    slots = {lanes + 3, namespace('pausable'), namespace('blacklist') + 1,
             namespace('blacklist') + 3, mapping(partners + 2, ROUTER)}
    for i, asset in enumerate(BASES):
        slots.update([mapping(lanes, asset), mapping(lanes + 1, asset),
                      mapping(lanes + 2, i // 2), mapping(namespace('pancakeGuard'), i),
                      mapping(namespace('moolahGuard'), i)])
    assets = BASES + [CASH]
    for asset in assets:
        slots.update(mapping(namespace('reserves'), asset) + i for i in range(3))
        slots.update(mapping(namespace('positions') + 2, asset) + i for i in range(4))
        slots.add(mapping(mapping(partners + 1, ROUTER), asset))
    slots = sorted(slots)
    calls = [('eth_getStorageAt', ['0x' + CORE, hex(slot), block]) for slot in slots]
    values = []
    for i in range(0, len(calls), 20):
        values.extend(rpc(calls[i:i + 20]))
    storage = dict(zip(slots, map(lambda v: int(v, 16), values)))
    assert storage[lanes + 3] % (1 << 64) == len(BASES)
    for i, base in enumerate(BASES):
        assert storage[mapping(lanes, base)] % (1 << 64) == i + 1

    def call(contract, signature, arg=''):
        selector = word(digest(signature.encode())).hex()[:8]
        return ('eth_call', [{'to': '0x' + contract, 'data': '0x' + selector + arg}, block])

    version, cash, *balances = rpc([call(CORE, 'laneStorageVersion()'), call(CORE, 'cash()'),
                                    ('eth_getBalance', ['0x' + CORE, block])] +
                                   [call(a, 'balanceOf(address)', CORE.zfill(64)) for a in assets[1:]])
    assert int(version, 16) == 5 and cash[-40:] == CASH
    assert parent['hash'] == rpc([header])[0]['hash']
    print(json.dumps(dict(block=int(block, 16), hash=parent['hash'][2:], core=CORE, router=ROUTER,
                          cash=CASH, bases=BASES,
                          storage={word(k).hex(): word(v).hex() for k, v in storage.items() if v},
                          balances={k: word(int(v, 16)).hex() for k, v in zip(assets, balances)}),
                     indent=2))


if __name__ == '__main__':
    capture()
