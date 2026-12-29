-- The instance the leader catches up before it makes it active. NULL when no switch runs.
--
-- ADD COLUMN takes an ACCESS EXCLUSIVE lock on protocol_system, and the foreign key takes a SHARE
-- ROW EXCLUSIVE lock on tycho.protocol_instance. While the first one waits, new reads of
-- protocol_system wait behind it. If a lock isn't granted within the timeout, the migration fails
-- and the restarted process tries again.
SET LOCAL lock_timeout = '5s';

ALTER TABLE public.protocol_system
    ADD COLUMN switching_to int4 REFERENCES tycho.protocol_instance (id);
