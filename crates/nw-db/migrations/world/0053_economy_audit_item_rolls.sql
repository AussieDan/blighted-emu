-- SPDX-License-Identifier: AGPL-3.0-or-later
-- What an audited item keeps of its own: the economy audit row of an item stack holds its rolls
-- and look as a delivery does (migration 0030), so that a staff rollback gives the stack back
-- with its gear score and perks, not a base item of the item's data values.
--
-- A NULL column keeps the rule of rows stored before this migration: the item's data value.

ALTER TABLE economy_audit
    ADD COLUMN gear_score INTEGER CHECK (gear_score >= 0),
    ADD COLUMN durability INTEGER CHECK (durability >= 0),
    ADD COLUMN perks TEXT[],
    ADD COLUMN bound BOOLEAN,
    ADD COLUMN dye SMALLINT[] NOT NULL DEFAULT '{0,0,0,0}',
    ADD COLUMN appearance BIGINT NOT NULL DEFAULT 0
        CHECK (appearance >= 0 AND appearance <= 4294967295),
    ADD COLUMN skin_dye SMALLINT[] NOT NULL DEFAULT '{0,0,0,0}';
