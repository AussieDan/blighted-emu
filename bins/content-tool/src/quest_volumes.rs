// SPDX-License-Identifier: AGPL-3.0-or-later
//! `content-tool quest-volumes`: the quest volume file ([`nw_world::quest_volumes`]) of one
//! level, from the game paks. The level walk and the volume rule are
//! [`crate::collision::level_quest_volumes`].

use std::collections::HashSet;
use std::path::PathBuf;

use nw_content::layout::{ContentLayout, QUEST_VOLUMES};
use nw_world::quest_volumes::{LevelQuestVolumes, QuestVolumesError};

use crate::collision::{CollisionError, PakIndex, level_quest_volumes};

/// What made the file.
const SOURCE: &str = "content-tool quest-volumes (game paks)";

/// A failed build.
#[derive(Debug, thiserror::Error)]
pub enum QuestVolumesBuildError {
    /// The level's slices cannot be read.
    #[error(transparent)]
    Level(#[from] CollisionError),
    /// The file cannot be written or read back.
    #[error(transparent)]
    File(#[from] QuestVolumesError),
    /// The written file reads back other than it was written.
    #[error("{0} reads back other than written")]
    Reload(PathBuf),
}

/// What a build did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuestVolumesReport {
    /// The file written.
    pub path: PathBuf,
    /// Slice placements read.
    pub placements: usize,
    /// Distinct slices read.
    pub slices: usize,
    /// The volumes written.
    pub volumes: usize,
    /// Their distinct tags (any case).
    pub tags: usize,
    /// The tagged entities with no volume: no detection shape, or one of a kind not read.
    pub unread: usize,
    /// The distinct tags (any case) that only such entities carry: tags with no volume.
    pub tags_without_volume: usize,
}

/// Builds, writes and reloads the quest volume file of `level`.
///
/// # Errors
///
/// Returns [`QuestVolumesBuildError`] when the level's slices cannot be read or the file cannot
/// be written.
pub fn build_quest_volumes(
    index: &PakIndex,
    level: &str,
    layout: &ContentLayout,
) -> Result<QuestVolumesReport, QuestVolumesBuildError> {
    let found = level_quest_volumes(index, level)?;
    let file = LevelQuestVolumes {
        source: SOURCE.to_owned(),
        level: level.to_owned(),
        volumes: found.volumes,
        unread: found.unread,
    };
    let path = layout.level_file(QUEST_VOLUMES, level);
    file.write(&path)?;
    if LevelQuestVolumes::load(layout, level)? != file {
        return Err(QuestVolumesBuildError::Reload(path));
    }
    let tags = file.tags();
    let without_volume: HashSet<String> = file
        .unread
        .iter()
        .map(|tag| tag.to_lowercase())
        .filter(|tag| !tags.contains(tag))
        .collect();
    Ok(QuestVolumesReport {
        path,
        placements: found.placements,
        slices: found.slices,
        volumes: file.volumes.len(),
        tags: tags.len(),
        unread: file.unread.len(),
        tags_without_volume: without_volume.len(),
    })
}
