-- SPDX-License-Identifier: AGPL-3.0-or-later
-- The daily economy check (anti-cheat notes 2026-11-28, build step 7): the world's total coins
-- and item units once a day, so a sudden jump (a dupe) shows. The director writes one row a day.
-- Coins are in the wallet's unit (hundredths of a coin, as the trading post's prices); they
-- count the wallets, the company treasuries, the open buy orders and the deliveries owed.
-- Items count the units in the bags and storage chests, the open sell orders and the
-- deliveries owed.

CREATE TABLE economy_daily (
    day DATE PRIMARY KEY,
    coins BIGINT NOT NULL CHECK (coins >= 0),
    items BIGINT NOT NULL CHECK (items >= 0),
    taken_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- A jump of the daily totals is a world audit row of the kind 'economy', which names no
-- player: command 'daily_check', target the day, detail the totals before and after.
ALTER TABLE world_audit DROP CONSTRAINT world_audit_kind;
ALTER TABLE world_audit ALTER COLUMN account_id DROP NOT NULL;
ALTER TABLE world_audit ALTER COLUMN character_id DROP NOT NULL;
ALTER TABLE world_audit ADD CONSTRAINT world_audit_kind CHECK (
    kind IN ('gm_command', 'suspect', 'economy')
    AND (kind = 'economy' OR (account_id IS NOT NULL AND character_id IS NOT NULL))
);
