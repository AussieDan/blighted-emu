-- SPDX-License-Identifier: AGPL-3.0-or-later
-- Staff actions of the admin site (anti-cheat notes 2026-11-28, "Staff roles and actions").
--
-- A temporary ban, a chat mute and a jail are times on the account: each ends by itself when
-- its time has passed. account.banned stays the permanent ban; an account is banned while
-- banned is true or banned_until is in the future. An unban clears both.
--
-- report_review: the reports (world table player_report) that staff closed. The report ids are
-- per world database, so the key holds the world.
--
-- economy_rollback: the economy_audit rows (world database) that staff rolled back. A row is
-- rolled back once only: a second rollback of the same row is refused.

ALTER TABLE account ADD COLUMN banned_until TIMESTAMPTZ NULL;
ALTER TABLE account ADD COLUMN chat_muted_until TIMESTAMPTZ NULL;
ALTER TABLE account ADD COLUMN jailed_until TIMESTAMPTZ NULL;

CREATE TABLE report_review (
    world_id UUID NOT NULL,
    report_id BIGINT NOT NULL,
    closed_by UUID NULL,
    closed_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    outcome TEXT NOT NULL CHECK (outcome <> ''),
    PRIMARY KEY (world_id, report_id)
);

CREATE TABLE economy_rollback (
    world_id UUID NOT NULL,
    audit_id BIGINT NOT NULL,
    character_id UUID NOT NULL,
    rolled_back_by UUID NULL,
    rolled_back_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (world_id, audit_id)
);
