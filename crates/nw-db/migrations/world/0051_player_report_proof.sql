-- SPDX-License-Identifier: AGPL-3.0-or-later
-- The proof of a player report (anti-cheat notes 2026-11-28, build step 6): what the social
-- service and the sims knew when the report came. One JSON object:
--
--   at_ms, reason, category: the Unix time of the report and the client's values.
--   reporter: sim, place (level, position), refusals.
--   target: sim, place, refusals, online, chat (its last chat lines), audit (its last
--   world_audit rows, added by the insert).
--
-- A place is null when the sim did not answer or the player was not on it. Reports from
-- before this migration have the empty object.

ALTER TABLE player_report
    ADD COLUMN proof JSONB NOT NULL DEFAULT '{}'
        CONSTRAINT player_report_proof_object CHECK (jsonb_typeof(proof) = 'object');
