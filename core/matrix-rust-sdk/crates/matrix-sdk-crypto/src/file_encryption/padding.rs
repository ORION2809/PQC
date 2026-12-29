//! Files of a rounded size.
//!
//! An encrypted file is as long as the file itself. Whoever owns the server and
//! has a file can tell from that who sends it. With zeros behind it, many files
//! have the same size: at most a sixteenth is added, or as much as makes four
//! kilobytes of something very small.
//!
//! What was added ends with the length of the file and a mark. So the reader
//! needs nothing else, and files without it stay as they are.

use std::io::{Read, Result};

/// Says that the eight bytes before it are the length of the file.
const MARK: [u8; 16] = *b"\x91\xd4nacre-length\x0a\xe7";
const END: usize = 8 + MARK.len();
const SMALLEST: usize = 4096;

/// The size of the encrypted file for one with this many bytes.
pub fn padded_size(length: usize) -> usize {
    let needed = length.saturating_add(END).max(SMALLEST);
    // Sixteen sizes from one power of two to the next.
    let step = 1 << (needed.ilog2() - 4);
    needed.checked_next_multiple_of(step).unwrap_or(needed)
}

/// Reads a file and then what makes its size a round one.
#[derive(Debug)]
pub struct PaddedFile<R> {
    file: R,
    length: usize,
    /// What comes after the file, from the moment it was read to its end.
    rest: Option<std::io::Cursor<Vec<u8>>>,
}

impl<R: Read> PaddedFile<R> {
    /// Wraps the reader of a file.
    pub fn new(file: R) -> Self {
        Self { file, length: 0, rest: None }
    }
}

impl<R: Read> Read for PaddedFile<R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if let Some(rest) = &mut self.rest {
            return rest.read(buf);
        }
        if buf.is_empty() {
            return Ok(0);
        }
        let read = self.file.read(buf)?;
        self.length += read;
        if read > 0 {
            return Ok(read);
        }
        let mut rest = vec![0; padded_size(self.length) - self.length - END];
        rest.extend((self.length as u64).to_be_bytes());
        rest.extend(MARK);
        self.rest.insert(std::io::Cursor::new(rest)).read(buf)
    }
}

/// Takes away what [`PaddedFile`] added. A file that has nothing of it stays as
/// it is.
pub fn remove_padding(file: &mut Vec<u8>) {
    let Some(rest) = file.strip_suffix(&MARK) else { return };
    let Some((_, length)) = rest.split_last_chunk::<8>() else { return };
    let Ok(length) = usize::try_from(u64::from_be_bytes(*length)) else { return };
    // Only the one size that the sender's app would have made. The rest are
    // zeros, or it's a file that ends like that by itself.
    if length < file.len()
        && padded_size(length) == file.len()
        && file[length..file.len() - END].iter().all(|byte| *byte == 0)
    {
        file.truncate(length);
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use super::{END, MARK, PaddedFile, padded_size, remove_padding};
    use crate::{AttachmentDecryptor, AttachmentEncryptor};

    fn padded(file: &[u8]) -> Vec<u8> {
        let mut all = Vec::new();
        PaddedFile::new(file).read_to_end(&mut all).unwrap();
        all
    }

    #[test]
    fn test_a_file_comes_out_as_it_went_in() {
        for length in [0, 1, 4071, 4072, 4073, 5000, 65_000, 1_000_000] {
            let file: Vec<u8> = (0..length).map(|at| (at % 251) as u8).collect();
            let mut inner = PaddedFile::new(Cursor::new(&file));
            let mut encryptor = AttachmentEncryptor::new(&mut inner);
            let mut encrypted = Vec::new();
            encryptor.read_to_end(&mut encrypted).unwrap();
            let info = encryptor.finish();
            assert_eq!(encrypted.len(), padded_size(length));

            let mut encrypted = Cursor::new(encrypted);
            let mut decryptor = AttachmentDecryptor::new(&mut encrypted, info).unwrap();
            let mut decrypted = Vec::new();
            decryptor.read_to_end(&mut decrypted).unwrap();
            remove_padding(&mut decrypted);
            assert_eq!(decrypted, file);
        }
    }

    #[test]
    fn test_many_files_have_the_same_size() {
        assert_eq!(padded_size(0), padded_size(4000));
        assert_eq!(padded_size(1_000_000), padded_size(1_010_000));
        let sizes: std::collections::BTreeSet<_> = (1 << 20..2 << 20).map(padded_size).collect();
        assert!(sizes.len() <= 18, "{}", sizes.len());
        for length in [4096, 70_000, 1 << 20, 50_000_000, 99_999_999] {
            let size = padded_size(length);
            assert!(size >= length + END && size <= length + length / 16 + 512, "{length}: {size}");
        }
        assert_eq!(padded_size(usize::MAX), usize::MAX);
    }

    #[test]
    fn test_other_files_stay_as_they_are() {
        let stays = |file: Vec<u8>| {
            let mut read = file.clone();
            remove_padding(&mut read);
            assert_eq!(read, file);
        };
        stays(Vec::new());
        stays(b"Hello".to_vec());
        stays(MARK.to_vec());
        stays([&[0xff; 8][..], &MARK].concat());
        stays([&5u64.to_be_bytes()[..], &MARK].concat());
        // Another length than the one that makes this size, and something between.
        let mut wrong = padded(b"Hello");
        let at = wrong.len() - END;
        wrong[at + 7] = 200;
        wrong[at + 6] = 200;
        stays(wrong);
        let mut something = padded(b"Hello");
        something[100] = 1;
        stays(something);
        // Two layers: only the outer one goes.
        let inner = padded(b"Hello");
        let mut both = padded(&inner);
        remove_padding(&mut both);
        assert_eq!(both, inner);
    }
}
