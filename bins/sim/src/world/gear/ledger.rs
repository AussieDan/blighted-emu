// SPDX-License-Identifier: AGPL-3.0-or-later
//! The reason of every change of a player's items (anti-cheat notes 2026-11-28, reason codes):
//! each call of [`Gear`] that adds, takes, uses or moves items into or out of a player's
//! holdings (bag, worn slots and storage chests) names an [`ItemReason`], and the change goes
//! into the gear's ledger ([`Gear::take_item_changes`]) with the item and the count. A move
//! inside the holdings (bag to storage, an equip) is no change. The anti-cheat watch reads it ([`super::super::anti_cheat`]), as
//! it reads the coin changes ([`super::super::wallet`]).

use super::Gear;

/// Why a player's items changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(in crate::world) enum ItemReason {
    /// A mob's loot or a chest's.
    Loot,
    /// A quest's reward, a quest item given or taken back.
    Quest,
    /// A game event's or a world event's reward.
    GameEvent,
    /// A craft: its ingredients taken, its result given.
    Craft,
    /// A gather: what the node gave, the tool's use.
    Gather,
    /// A salvage: the item taken, what it gave.
    Salvage,
    /// A player trade.
    Trade,
    /// The trading post: a posted stack, a delivery (into the bag or a settlement's storage).
    TradingPost,
    /// A shop purchase or a currency conversion.
    Shop,
    /// A game master's give or take.
    GmGive,
    /// A staff action of the admin site (a rollback's take).
    Staff,
    /// A use of the item: a consumable, ammo, a kit, a cost paid in items.
    Use,
    /// A fishing catch, a bait.
    Fishing,
    /// An expedition's, a dungeon's or an encounter's own items and rewards.
    Instance,
    /// A drop out of the holdings, or the pick-up of a dropped bag.
    Drop,
    /// A house, a camp or a land claim's item.
    Housing,
    /// A war, an Outpost Rush or another player-versus-player mode's item.
    Pvp,
    /// The starter kit, a tutorial step's item.
    Tutorial,
}

impl ItemReason {
    /// The reason's name in a flag row.
    pub(in crate::world) const fn name(self) -> &'static str {
        match self {
            Self::Loot => "loot",
            Self::Quest => "quest",
            Self::GameEvent => "game_event",
            Self::Craft => "craft",
            Self::Gather => "gather",
            Self::Salvage => "salvage",
            Self::Trade => "trade",
            Self::TradingPost => "trading_post",
            Self::Shop => "shop",
            Self::GmGive => "gm_give",
            Self::Staff => "staff",
            Self::Use => "use",
            Self::Fishing => "fishing",
            Self::Instance => "instance",
            Self::Drop => "drop",
            Self::Housing => "housing",
            Self::Pvp => "pvp",
            Self::Tutorial => "tutorial",
        }
    }
}

/// One change of a player's items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::world) struct ItemChange {
    /// Why.
    pub(in crate::world) reason: ItemReason,
    /// The item id.
    pub(in crate::world) item_id: String,
    /// The count it gained (below 0: lost).
    pub(in crate::world) delta: i64,
}

impl Gear {
    /// Notes that `delta` of `item_id` came into (above 0) or left the holdings for `reason`.
    pub(super) fn note_items(&mut self, reason: ItemReason, item_id: &str, delta: i64) {
        if delta == 0 {
            return;
        }
        self.item_changes.push(ItemChange {
            reason,
            item_id: item_id.to_owned(),
            delta,
        });
    }

    /// The item changes since the last call, oldest first.
    pub(in crate::world) fn take_item_changes(&mut self) -> Vec<ItemChange> {
        std::mem::take(&mut self.item_changes)
    }
}
