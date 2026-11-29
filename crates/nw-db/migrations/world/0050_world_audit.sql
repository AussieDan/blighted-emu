-- SPDX-License-Identifier: AGPL-3.0-or-later
-- The audit log of what happens in the world (anti-cheat notes 2026-11-28, build steps 1 and 2):
-- the GM commands that the sims run, and the flags that the sims give to players whose refused
-- actions look like a cheat. It has the column shape of the global admin_audit (who, command,
-- target, detail, result), with the kind of the row, the character and the sim. It is in the
-- world database because a later kind (the reason of a gold or item change) must be written in
-- the same transaction as the change.
--
-- kind 'gm_command': command is the GM command word, target the words after it, result
-- 'accepted' or 'refused: <why>'.
-- kind 'suspect': command is the source of the refusals (move, attack, gm_chat, gm_call),
-- target the reason of the refusal that made the flag, detail the score and the counts,
-- result 'flagged'.
--
-- A later kind is a new migration that replaces the world_audit_kind check. The rows stay when
-- an account or a character is removed: they are a record of what happened and name ids only.

CREATE TABLE world_audit (
    id BIGSERIAL PRIMARY KEY,
    at TIMESTAMPTZ NOT NULL,
    kind TEXT NOT NULL CONSTRAINT world_audit_kind CHECK (kind IN ('gm_command', 'suspect')),
    sim TEXT NOT NULL,
    account_id UUID NOT NULL,
    character_id UUID NOT NULL,
    command TEXT NOT NULL,
    target TEXT NOT NULL,
    detail JSONB NOT NULL,
    result TEXT NOT NULL
);

CREATE INDEX world_audit_character_idx ON world_audit (character_id, id);
CREATE INDEX world_audit_account_idx ON world_audit (account_id, id);
CREATE INDEX world_audit_kind_idx ON world_audit (kind, id);
