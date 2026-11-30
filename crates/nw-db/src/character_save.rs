// SPDX-License-Identifier: AGPL-3.0-or-later
//! The whole save of one character (its items, storage, loadouts and progression with the
//! coins) inside the transaction of an economy change: a player trade ([`crate::record_trade`])
//! and a trading post order ([`crate::post_order`], [`crate::complete_order`]) store the
//! characters they changed with their own rows, so a sim that stops between them can neither
//! lose nor double a change (anti-cheat notes 2026-11-28, transactions for trades). Each part
//! keeps the guard of its own save: a state taken earlier than the stored one changes nothing.

use sqlx::{Postgres, Transaction};
use uuid::Uuid;

use crate::error::DbError;
use crate::items::{SavedInventory, SavedItem, save_items_in};
use crate::progression::{SavedProgression, save_progression_in};

/// One character's whole state at one time, as its item and progression saves take it.
#[derive(Debug, Clone, PartialEq)]
pub struct CharacterSave {
    /// The character.
    pub character: Uuid,
    /// Its items ([`crate::save_character_items`]).
    pub items: Vec<SavedItem>,
    /// Its storage chests and loadouts.
    pub inventory: SavedInventory,
    /// Its progression and coins ([`crate::save_character_progression`]).
    pub progression: SavedProgression,
    /// When the state was taken, Unix ms.
    pub taken_at_ms: u64,
}

/// Stores `saves` in `transaction` (it does not commit).
///
/// # Errors
///
/// Returns [`DbError::NoSuchCharacter`] for a character the world does not have, and the errors
/// of the item and progression saves.
pub(crate) async fn save_characters_in(
    transaction: &mut Transaction<'_, Postgres>,
    saves: &[CharacterSave],
) -> Result<(), DbError> {
    for save in saves {
        save_items_in(
            transaction,
            save.character,
            &save.items,
            &save.inventory,
            save.taken_at_ms,
        )
        .await?;
        save_progression_in(
            transaction,
            save.character,
            &save.progression,
            save.taken_at_ms,
        )
        .await?;
    }
    Ok(())
}
