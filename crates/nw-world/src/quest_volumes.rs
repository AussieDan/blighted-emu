// SPDX-License-Identifier: AGPL-3.0-or-later
//! The quest volume file of a level (trigger volumes finding 2026-11-29): every entity of the
//! level as it loads that carries an `ObjectiveDetectionVolumeComponent`, as a [`QuestVolume`]
//! in the world. A `TaskTriggerArea` whose `TP_TargetTag` is a volume's tag ends while the
//! player's body is in that volume.
//!
//! `content-tool quest-volumes` writes the file from the game paks: the slices that the level's
//! capitals and chunk lists place, and the slices those spawn as the level loads.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use nw_content::layout::{ContentLayout, QUEST_VOLUMES, write_atomic};
use serde::{Deserialize, Serialize};

use crate::collision::QuestVolume;

/// A bad quest volume file.
#[derive(Debug, thiserror::Error)]
pub enum QuestVolumesError {
    /// The file cannot be read or written.
    #[error("quest volume file {path}: {source}")]
    Io {
        /// The file.
        path: PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// The file is not the table.
    #[error("quest volume file: {0}")]
    Json(#[from] serde_json::Error),
}

/// The quest volumes of one level.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LevelQuestVolumes {
    /// What made the file.
    pub source: String,
    /// The level folder.
    pub level: String,
    /// The volumes, in the order the level places them.
    pub volumes: Vec<QuestVolume>,
    /// The tag of each tagged entity whose volume the file does not hold: it has no detection
    /// shape, or one of a kind that is not read.
    pub unread: Vec<String>,
}

impl LevelQuestVolumes {
    /// The file of level `level` of `layout`.
    ///
    /// # Errors
    ///
    /// Returns [`QuestVolumesError`] when the file cannot be read or is not the table.
    pub fn load(layout: &ContentLayout, level: &str) -> Result<Self, QuestVolumesError> {
        let path = layout.level_file(QUEST_VOLUMES, level);
        let text = std::fs::read_to_string(&path)
            .map_err(|source| QuestVolumesError::Io { path, source })?;
        Self::parse(&text)
    }

    /// The file in `text`.
    ///
    /// # Errors
    ///
    /// Returns [`QuestVolumesError`] when the text is not the table.
    pub fn parse(text: &str) -> Result<Self, QuestVolumesError> {
        Ok(serde_json::from_str(text)?)
    }

    /// Writes it to `path`.
    ///
    /// # Errors
    ///
    /// Returns [`QuestVolumesError`] when the file cannot be written.
    pub fn write(&self, path: &Path) -> Result<(), QuestVolumesError> {
        write_atomic(path, serde_json::to_string(self)?.as_bytes()).map_err(|source| {
            QuestVolumesError::Io {
                path: path.to_owned(),
                source,
            }
        })
    }

    /// The lowercase tag of each volume.
    pub fn tags(&self) -> HashSet<String> {
        self.volumes
            .iter()
            .map(|volume| volume.tag.to_lowercase())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collision::Geometry;

    /// A made-up level with one box and one sphere.
    const VOLUMES: &str = r#"{
        "source": "test",
        "level": "newworld_vitaeeterna",
        "volumes": [
            {
                "tag": "Hall_Box",
                "shape": {"Box": {"half_extents": [4.0, 5.0, 2.5]}},
                "place": [[1.0, 0.0, 0.0, 100.0], [0.0, 1.0, 0.0, 200.0], [0.0, 0.0, 1.0, 30.0]]
            },
            {
                "tag": "Scene_Sphere",
                "shape": {"Sphere": {"radius": 7.0}},
                "place": [[1.0, 0.0, 0.0, 80.0], [0.0, 1.0, 0.0, 200.0], [0.0, 0.0, 1.0, 30.0]]
            }
        ],
        "unread": ["No_Shape"]
    }"#;

    #[test]
    fn the_file_reads_its_volumes_and_writes_them_back() {
        let volumes = LevelQuestVolumes::parse(VOLUMES).expect("the file");
        assert_eq!(volumes.volumes.len(), 2);
        assert_eq!(
            volumes.volumes[0].shape,
            Geometry::Box {
                half_extents: [4.0, 5.0, 2.5]
            }
        );
        assert_eq!(volumes.volumes[1].centre(), [80.0, 200.0, 30.0]);
        assert_eq!(volumes.unread, ["No_Shape"]);
        assert_eq!(
            volumes.tags(),
            HashSet::from(["hall_box".to_owned(), "scene_sphere".to_owned()])
        );
        let dir = tempfile::tempdir().expect("a folder");
        let path = dir.path().join("quest-volumes.json");
        volumes.write(&path).expect("write");
        let text = std::fs::read_to_string(&path).expect("read");
        assert_eq!(LevelQuestVolumes::parse(&text).expect("the file"), volumes);
    }

    #[test]
    fn a_text_that_is_no_table_is_refused() {
        assert!(matches!(
            LevelQuestVolumes::parse("[]"),
            Err(QuestVolumesError::Json(_))
        ));
    }
}
