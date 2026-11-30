-- SPDX-License-Identifier: AGPL-3.0-or-later
-- The reasons of the coin and item changes of the players (anti-cheat notes 2026-11-28, reason
-- codes). Each sim writes what its players gained and lost, summed by character, reason and
-- item over a short time, from its wallets and gear ledgers; the director's daily economy check
-- sums each day by reason, so the reason of a jump shows.

CREATE TABLE economy_change (
    change_id BIGSERIAL PRIMARY KEY,
    at TIMESTAMPTZ NOT NULL,
    sim TEXT NOT NULL,
    character_id UUID NOT NULL,
    -- 'coins' (hundredths of a coin) or 'items' (units of item_id).
    kind TEXT NOT NULL CHECK (kind IN ('coins', 'items')),
    -- The sim's reason name (`loot`, `trade`, `trading_post`, ...).
    reason TEXT NOT NULL,
    item_id TEXT,
    gained BIGINT NOT NULL CHECK (gained >= 0),
    lost BIGINT NOT NULL CHECK (lost >= 0),
    CHECK ((kind = 'items') = (item_id IS NOT NULL))
);

CREATE INDEX economy_change_by_time ON economy_change (at);
CREATE INDEX economy_change_by_character ON economy_change (character_id, at);

-- The day's sums by kind and reason, one row each, written by the daily check for the day
-- before it.
CREATE TABLE economy_daily_reason (
    day DATE NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('coins', 'items')),
    reason TEXT NOT NULL,
    gained BIGINT NOT NULL CHECK (gained >= 0),
    lost BIGINT NOT NULL CHECK (lost >= 0),
    PRIMARY KEY (day, kind, reason)
);
