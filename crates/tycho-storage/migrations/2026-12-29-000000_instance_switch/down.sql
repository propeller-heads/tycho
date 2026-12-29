-- Takes an ACCESS EXCLUSIVE lock on protocol_system, and one on tycho.protocol_instance because the
-- foreign key goes too. New reads of both tables wait behind them until the transaction ends. The
-- timeout applies to each lock, and has no effect outside a transaction.
SET LOCAL lock_timeout = '5s';

ALTER TABLE public.protocol_system
    DROP COLUMN switching_to;
