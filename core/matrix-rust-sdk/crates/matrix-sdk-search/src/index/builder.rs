use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use ruma::{OwnedRoomId, RoomId};
use sha2::{Digest as _, Sha256};
use tantivy::{
    Index,
    directory::{MmapDirectory, error::OpenDirectoryError},
};
use tracing::warn;
use zeroize::Zeroizing;

use crate::{
    encrypted::encrypted_dir::EncryptedMmapDirectory,
    error::IndexError,
    index::{Incomplete, RoomIndex},
    schema::{MatrixSearchIndexSchema, RoomMessageSchema},
};

/// The name of the directory for a room's index.
///
/// The server chooses the ID, and hardly anything in it is ruled out. As it is
/// it could lead out of the directory for all indexes, so an ID with anything
/// but the usual letters gets a name made from its hash.
///
/// An encrypted index, which has a key, always gets such a name, made with the
/// key. Whoever has the disk or a copy of it learns nothing about which rooms
/// there are.
pub fn directory_name(room_id: &RoomId, key: Option<&str>) -> String {
    let id = room_id.as_str();
    let named = |hash: Sha256| {
        // It begins like a room ID, so that it's found among other files.
        hash.finalize().iter().fold("!".to_owned(), |name, byte| format!("{name}{byte:02x}"))
    };
    if let Some(key) = key {
        let length = (key.len() as u64).to_be_bytes();
        let hash = Sha256::new().chain_update("search directory/1/").chain_update(length);
        return named(hash.chain_update(key).chain_update(id));
    }
    let is_usual = |letter: char| letter.is_ascii_alphanumeric() || "!:._-".contains(letter);

    if id.len() <= 128 && id.chars().all(is_usual) {
        id.to_owned()
    } else {
        named(Sha256::new().chain_update(id))
    }
}

/// Builder for [`RoomIndex`].
pub struct RoomIndexBuilder {}

impl RoomIndexBuilder {
    /// Make an index on disk
    pub fn new_on_disk<R: Into<OwnedRoomId>>(
        path: PathBuf,
        room_id: R,
    ) -> PhysicalRoomIndexBuilder {
        PhysicalRoomIndexBuilder::new(path, room_id.into())
    }

    /// Make an index in memory
    pub fn new_in_memory<R: Into<OwnedRoomId>>(room_id: R) -> MemoryRoomIndexBuilder {
        MemoryRoomIndexBuilder::new(room_id.into())
    }
}

/// Incomplete builder for [`RoomIndex`] on disk.
pub struct PhysicalRoomIndexBuilder {
    path: PathBuf,
    room_id: OwnedRoomId,
}

impl PhysicalRoomIndexBuilder {
    /// Make an new [`PhysicalRoomIndexBuilder`]
    pub(crate) fn new(path: PathBuf, room_id: OwnedRoomId) -> PhysicalRoomIndexBuilder {
        PhysicalRoomIndexBuilder { path, room_id }
    }

    /// Make an unencrypted index
    pub fn unencrypted(&self) -> UnencryptedPhysicalRoomIndexBuilder {
        UnencryptedPhysicalRoomIndexBuilder {
            path: self.path.clone(),
            room_id: self.room_id.clone(),
        }
    }

    /// Make an index encrypted with the given high-entropy key
    pub fn encrypted<K: Into<String>>(&self, key: K) -> EncryptedPhysicalRoomIndexBuilder {
        EncryptedPhysicalRoomIndexBuilder {
            path: self.path.clone(),
            room_id: self.room_id.clone(),
            key: Zeroizing::new(key.into()),
        }
    }
}

/// Complete builder for [`RoomIndex`] on disk.
pub struct UnencryptedPhysicalRoomIndexBuilder {
    path: PathBuf,
    room_id: OwnedRoomId,
}

impl UnencryptedPhysicalRoomIndexBuilder {
    /// Build the [`RoomIndex`]
    pub fn build(&self) -> Result<RoomIndex, IndexError> {
        let path = self.path.join(directory_name(&self.room_id, None));
        let mmap_dir = match MmapDirectory::open(path) {
            Ok(dir) => Ok(dir),
            Err(err) => match err {
                OpenDirectoryError::DoesNotExist(path) => {
                    fs::create_dir_all(path.clone()).map_err(|err| {
                        OpenDirectoryError::IoError {
                            io_error: Arc::new(err),
                            directory_path: path.to_path_buf(),
                        }
                    })?;
                    MmapDirectory::open(path)
                }
                _ => Err(err),
            },
        }?;
        let schema = RoomMessageSchema::new();
        let index = Index::open_or_create(mmap_dir, schema.as_tantivy_schema())?;
        Ok(RoomIndex::new_with(index, schema, &self.room_id))
    }
}

/// Complete builder for [`RoomIndex`] on disk.
pub struct EncryptedPhysicalRoomIndexBuilder {
    path: PathBuf,
    room_id: OwnedRoomId,
    key: Zeroizing<String>,
}

impl EncryptedPhysicalRoomIndexBuilder {
    /// Build the [`RoomIndex`].
    ///
    /// An existing index that can't be opened, e.g. because it was encrypted
    /// with another key or in an older format, is deleted and recreated.
    pub fn build(&self) -> Result<RoomIndex, IndexError> {
        let path = self.path.join(directory_name(&self.room_id, Some(&self.key)));
        // From before it had such a name.
        let before = self.path.join(directory_name(&self.room_id, None));
        if before.exists() && !path.exists() {
            fs::rename(before, &path)?;
        }

        // Any failure to open recreates the index, as it can't tell a wrong
        // key from other errors.
        let mark = path.join("incomplete");
        let mut index = self.open(&path).or_else(|err| {
            warn!(room_id = %self.room_id, "Recreating the search index: {err}");
            // Not part of the upstream SDK: a later start has to know it, too.
            fs::write(&mark, [])?;
            // Without this one the rest isn't an index any more. If the app ends in the
            // middle of this, the next start mustn't take what's left for one.
            match fs::remove_file(path.join("meta.json")) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err)?,
                _ => {}
            }
            for entry in fs::read_dir(&path)? {
                let entry = entry?.path();
                if entry.is_dir() {
                    fs::remove_dir_all(entry)?;
                } else if entry != mark {
                    fs::remove_file(entry)?;
                }
            }
            self.open(&path)
        })?;
        if mark.exists() {
            index.incomplete = Some(Incomplete { mark, told: false });
        }
        Ok(index)
    }

    fn open(&self, path: &Path) -> Result<RoomIndex, IndexError> {
        let mmap_dir = EncryptedMmapDirectory::open_or_create(path, &self.key)?;
        let schema = RoomMessageSchema::new();
        let index = Index::open_or_create(mmap_dir, schema.as_tantivy_schema())?;
        Ok(RoomIndex::new_with(index, schema, &self.room_id))
    }
}

/// Builder for [`RoomIndex`] in memory
pub struct MemoryRoomIndexBuilder {
    room_id: OwnedRoomId,
}

impl MemoryRoomIndexBuilder {
    /// Make an new [`MemoryIndexBuilder`]
    pub(crate) fn new(room_id: OwnedRoomId) -> MemoryRoomIndexBuilder {
        MemoryRoomIndexBuilder { room_id }
    }

    /// Build the [`RoomIndex`]
    pub fn build(&self) -> RoomIndex {
        let schema = RoomMessageSchema::new();
        let index = Index::create_in_ram(schema.as_tantivy_schema());
        RoomIndex::new_with(index, schema, &self.room_id)
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Component, Path};

    use ruma::RoomId;

    use super::directory_name;

    #[test]
    fn test_the_name_of_an_encrypted_index_says_nothing_about_its_room() {
        let id = <&RoomId>::try_from("!abc:example.org").unwrap();
        let name = |key| directory_name(id, Some(key));

        assert_eq!(name("one"), name("one"));
        assert_ne!(name("one"), name("other"));
        assert!(!name("one").contains("abc"));
        assert!(RoomId::parse(name("one")).is_ok(), "it isn't found when all are cleared");
    }

    #[test]
    fn test_an_index_stays_in_its_directory() {
        let name = |id: &str| directory_name(<&RoomId>::try_from(id).unwrap(), None);

        for usual in ["!abc:example.org", "!0Zcm6tg5J4yXsAAOnvWPpDKaS6QTIoUnCJlkhYMF98o"] {
            assert_eq!(name(usual), usual);
        }
        for strange in ["!a/../../..", "!a\\..\\..", "!a/b", "!/etc", "!a b", "!\u{202e}a", "!a%2f"] {
            let name = name(strange);
            assert_eq!(name.len(), 65, "{strange}");
            let mut parts = Path::new(&name).components();
            assert!(matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none());
        }
        assert_ne!(name("!a/b"), name("!a/c"));
    }
}
