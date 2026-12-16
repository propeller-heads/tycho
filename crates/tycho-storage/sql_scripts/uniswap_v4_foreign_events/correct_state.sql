-- Sets the current state of the Uniswap V4 pools that foreign logs touched to the state that the
-- package indexing only PoolManager logs holds for them at the extractor's last stored block.
--
-- Run by correct_uniswap_v4_foreign_events.sh, which sets these psql variables:
--   protocol_system  extractor and protocol system name, e.g. uniswap_v4
--   chain            chain name, e.g. bsc
--   block_number     the block the diagnostic package was run at
--   finish           COMMIT, or ROLLBACK to only print the changes
-- and runs psql in a directory holding the inputs:
--   state.csv        external_id,attribute_name,value_hex,deleted
--   balances.csv     external_id,token_hex,balance_hex
--
-- Only current rows change. Updated attributes and balances keep their modify_tx and valid_from
-- and record the replaced value in previous_value, so a versioned read at any block from a row's
-- valid_from on returns the corrected value. Rows closed before that keep the wrong values.
\set ON_ERROR_STOP on

BEGIN;

-- Claims the writer epoch. It waits for any open write transaction of a running indexer, and once
-- committed, every later write of that indexer fails as fenced and stops its extractors. An
-- indexer started afterwards claims a new epoch and writes normally.
UPDATE writer_epoch SET epoch = epoch + 1;

CREATE TEMP TABLE params ON COMMIT DROP AS
SELECT
    :'protocol_system'::text AS protocol_system,
    :'chain'::text AS chain,
    :'block_number'::bigint AS block_number,
    c.id AS chain_id,
    b.ts AS block_ts
FROM extraction_state es
JOIN chain c ON c.id = es.chain_id
JOIN block b ON b.id = es.block_id
WHERE es.name = :'protocol_system'
  AND c.name = :'chain'
  AND b.number = :'block_number'::bigint;

DO $$
BEGIN
    IF (SELECT count(*) FROM params) <> 1 THEN
        RAISE EXCEPTION 'The extraction state of the extractor is not at the given block: '
            'the extractor is still running, or the diagnostic ran at another block.';
    END IF;
END $$;

-- The raw big-endian unsigned integer as a float, like the indexer's balance_float.
CREATE FUNCTION pg_temp.be_bytes_to_float(b bytea) RETURNS float8 AS $$
    SELECT coalesce(sum(get_byte(b, i)::numeric * power(256::numeric, length(b) - 1 - i)), 0)::float8
    FROM generate_series(0, length(b) - 1) AS i
$$ LANGUAGE sql IMMUTABLE;

CREATE TEMP TABLE correct_state (
    external_id text NOT NULL,
    attribute_name text NOT NULL,
    value_hex text NOT NULL,
    deleted boolean NOT NULL
) ON COMMIT DROP;
\copy correct_state FROM 'state.csv' WITH (FORMAT csv)

CREATE TEMP TABLE correct_balance (
    external_id text NOT NULL,
    token_hex text NOT NULL,
    balance_hex text NOT NULL
) ON COMMIT DROP;
\copy correct_balance FROM 'balances.csv' WITH (FORMAT csv)

CREATE TEMP TABLE target ON COMMIT DROP AS
SELECT
    pc.id AS component_id,
    pc.external_id,
    -- The indexer's hook orchestrator writes the balances of Euler hook pools from the hook's
    -- reported balances, not from the package.
    pc.attributes ->> 'hook_identifier' IS NOT DISTINCT FROM '0x' || encode('euler_v1'::bytea, 'hex')
        AS hook_reports_balances
FROM protocol_component pc
JOIN protocol_system ps ON ps.id = pc.protocol_system_id
JOIN params p ON p.chain_id = pc.chain_id
WHERE ps.name = p.protocol_system
  AND pc.external_id IN (SELECT external_id FROM correct_state);

DO $$
DECLARE
    missing text;
BEGIN
    SELECT string_agg(DISTINCT cs.external_id, ', ') INTO missing
    FROM correct_state cs
    WHERE cs.external_id NOT IN (SELECT external_id FROM target);
    IF missing IS NOT NULL THEN
        RAISE EXCEPTION 'Components not found for this protocol system and chain: %', missing;
    END IF;
END $$;

CREATE TEMP TABLE state_changes ON COMMIT DROP AS
SELECT
    t.component_id,
    t.external_id,
    cs.attribute_name,
    cs.deleted,
    decode(cs.value_hex, 'hex') AS correct_value,
    psd.attribute_value AS current_value,
    psd.attribute_name IS NOT NULL AS has_current
FROM correct_state cs
JOIN target t USING (external_id)
LEFT JOIN protocol_state_default psd
    ON psd.protocol_component_id = t.component_id
   AND psd.attribute_name = cs.attribute_name
WHERE (cs.deleted AND psd.attribute_name IS NOT NULL)
   OR (NOT cs.deleted AND psd.attribute_value IS DISTINCT FROM decode(cs.value_hex, 'hex'));

CREATE TEMP TABLE balance_changes ON COMMIT DROP AS
SELECT
    t.component_id,
    t.external_id,
    cbd.token_id,
    cb.token_hex,
    decode(cb.balance_hex, 'hex') AS correct_balance,
    cbd.new_balance AS current_balance
FROM correct_balance cb
JOIN target t USING (external_id)
JOIN params p ON TRUE
JOIN account a ON a.chain_id = p.chain_id AND a.address = decode(cb.token_hex, 'hex')
JOIN token tk ON tk.account_id = a.id
JOIN component_balance_default cbd
    ON cbd.protocol_component_id = t.component_id
   AND cbd.token_id = tk.id
WHERE NOT t.hook_reports_balances
  AND cbd.new_balance <> decode(cb.balance_hex, 'hex');

\echo 'Attribute changes (an empty correct value: the row is closed at the block):'
SELECT
    external_id,
    attribute_name,
    CASE WHEN has_current THEN '0x' || encode(current_value, 'hex') END AS current,
    CASE WHEN NOT deleted THEN '0x' || encode(correct_value, 'hex') END AS correct
FROM state_changes
ORDER BY external_id, attribute_name;

\echo 'Balance changes:'
SELECT
    external_id,
    '0x' || token_hex AS token,
    pg_temp.be_bytes_to_float(current_balance) AS current,
    pg_temp.be_bytes_to_float(correct_balance) AS correct
FROM balance_changes
ORDER BY external_id, token;

UPDATE protocol_state_default psd
SET attribute_value = sc.correct_value,
    previous_value = psd.attribute_value
FROM state_changes sc
WHERE sc.has_current
  AND NOT sc.deleted
  AND psd.protocol_component_id = sc.component_id
  AND psd.attribute_name = sc.attribute_name;

-- A tick without net liquidity has no current row. Closing the row at the block moves it out of
-- the default partition into the partition holding that day's history.
UPDATE protocol_state ps
SET valid_to = p.block_ts
FROM state_changes sc, params p
WHERE sc.deleted
  AND ps.tableoid = 'protocol_state_default'::regclass
  AND ps.protocol_component_id = sc.component_id
  AND ps.attribute_name = sc.attribute_name;

DO $$
BEGIN
    IF EXISTS (
        SELECT 1
        FROM protocol_state_default psd
        JOIN state_changes sc
            ON sc.component_id = psd.protocol_component_id
           AND sc.attribute_name = psd.attribute_name
        WHERE sc.deleted
    ) THEN
        RAISE EXCEPTION 'No protocol_state partition covers the block timestamp; closed rows stayed current.';
    END IF;
END $$;

-- A tick that has net liquidity but no current row: a foreign log removed it. The new row takes
-- the pool's current liquidity row's transaction, as the block's own transactions may not touch
-- the pool.
INSERT INTO protocol_state (
    attribute_name, attribute_value, previous_value, modify_tx, valid_from, valid_to,
    protocol_component_id
)
SELECT
    sc.attribute_name, sc.correct_value, NULL, liquidity.modify_tx, p.block_ts, liquidity.valid_to,
    sc.component_id
FROM state_changes sc
JOIN params p ON TRUE
JOIN protocol_state_default liquidity
    ON liquidity.protocol_component_id = sc.component_id
   AND liquidity.attribute_name = 'liquidity'
WHERE NOT sc.has_current
  AND NOT sc.deleted;

UPDATE component_balance_default cbd
SET new_balance = bc.correct_balance,
    previous_value = cbd.new_balance,
    balance_float = pg_temp.be_bytes_to_float(bc.correct_balance)
FROM balance_changes bc
WHERE cbd.protocol_component_id = bc.component_id
  AND cbd.token_id = bc.token_id;

-- TVL as the indexer computes it: the sum of balance_float / price over the tokens with a price.
UPDATE component_tvl ct
SET tvl = coalesce((
        SELECT sum(cbd.balance_float / tp.price)
        FROM component_balance_default cbd
        JOIN token_price tp ON tp.token_id = cbd.token_id
        WHERE cbd.protocol_component_id = ct.protocol_component_id
    ), 0),
    modified_ts = now()
WHERE ct.protocol_component_id IN (SELECT component_id FROM balance_changes);

:finish;
