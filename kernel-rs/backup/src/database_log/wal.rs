use anyhow::{Context, Result, ensure};
use std::{
    fs::File,
    io::{Cursor, Read, Seek, SeekFrom, Write},
};

const MAGIC: &[u8; 8] = b"KNWL0001";
const WAL_HEADER: usize = 32;
const FRAME_HEADER: usize = 24;
pub(super) const MAX_SEGMENT_BYTES: usize = 64 * 1024 * 1024;
const SEGMENT_HEADER_BYTES: u64 = MAGIC.len() as u64 + 8;
const COMMIT_HEADER_BYTES: u64 = 8;

fn encoded_bytes(page_size: u32, frames: u32, commits: usize) -> u64 {
    SEGMENT_HEADER_BYTES
        + COMMIT_HEADER_BYTES * commits as u64
        + (4 + u64::from(page_size)) * u64::from(frames)
}

#[derive(Clone, Copy)]
enum ByteOrder {
    Little,
    Big,
}

fn be(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes.try_into().expect("four bytes"))
}

fn add_checksum(order: ByteOrder, state: &mut [u32; 2], bytes: &[u8]) {
    for pair in bytes.chunks_exact(8) {
        let word = |bytes: &[u8]| match order {
            ByteOrder::Little => u32::from_le_bytes(bytes.try_into().expect("four bytes")),
            ByteOrder::Big => be(bytes),
        };
        state[0] = state[0]
            .wrapping_add(word(&pair[..4]))
            .wrapping_add(state[1]);
        state[1] = state[1]
            .wrapping_add(word(&pair[4..]))
            .wrapping_add(state[0]);
    }
}

fn page_size_valid(size: u32) -> bool {
    (512..=65536).contains(&size) && size.is_power_of_two()
}

/// The writer keeps this cursor for one SQLite WAL generation.
#[derive(Clone)]
pub struct WalCursor {
    header: [u8; WAL_HEADER],
    order: ByteOrder,
    checksum: [u32; 2],
    frames: u32,
    page_size: u32,
}

impl WalCursor {
    pub fn open(input: &mut (impl Read + Seek)) -> Result<Self> {
        input.seek(SeekFrom::Start(0))?;
        let mut header = [0; WAL_HEADER];
        input.read_exact(&mut header)?;
        let order = match be(&header[..4]) {
            0x377f0682 => ByteOrder::Little,
            0x377f0683 => ByteOrder::Big,
            _ => anyhow::bail!("SQLite WAL has invalid magic."),
        };
        ensure!(
            be(&header[4..8]) == 3007000,
            "Unsupported SQLite WAL format."
        );
        let page_size = be(&header[8..12]);
        ensure!(
            page_size_valid(page_size),
            "SQLite WAL has invalid page size."
        );
        let mut checksum = [0; 2];
        add_checksum(order, &mut checksum, &header[..24]);
        ensure!(
            checksum == [be(&header[24..28]), be(&header[28..32])],
            "SQLite WAL header checksum does not match."
        );
        Ok(Self {
            header,
            order,
            checksum,
            frames: 0,
            page_size,
        })
    }

    pub(super) fn plan_segments<'a>(&self, frames: &'a [u32]) -> Result<Vec<&'a [u32]>> {
        let mut segments = Vec::new();
        let mut start = 0;
        let mut start_frame = self.frames;
        let mut previous = self.frames;
        for (index, &end) in frames.iter().enumerate() {
            ensure!(
                end > previous,
                "SQLite WAL commit boundaries must advance the cursor."
            );
            ensure!(
                encoded_bytes(self.page_size, end - previous, 1) <= MAX_SEGMENT_BYTES as u64,
                "SQLite WAL commit exceeds the segment limit."
            );
            if encoded_bytes(self.page_size, end - start_frame, index - start + 1)
                > MAX_SEGMENT_BYTES as u64
            {
                segments.push(&frames[start..index]);
                start = index;
                start_frame = previous;
            }
            previous = end;
        }
        if start < frames.len() {
            segments.push(&frames[start..]);
        }
        Ok(segments)
    }

    pub(super) fn capture_commits(
        &mut self,
        input: &mut (impl Read + Seek),
        boundaries: &[u32],
    ) -> Result<Segment> {
        let last = *boundaries
            .last()
            .context("SQLite WAL segment has no commit boundaries.")?;
        self.capture_to(input, last, Some(boundaries))?
            .context("SQLite WAL segment has no new frames.")
    }

    /// Captures up to a commit boundary observed by SQLite's WAL hook.
    /// A refusal leaves the previous cursor available for recovery.
    pub fn capture(
        &mut self,
        input: &mut (impl Read + Seek),
        committed_frames: u32,
    ) -> Result<Option<Segment>> {
        self.capture_to(input, committed_frames, None)
    }

    fn capture_to(
        &mut self,
        input: &mut (impl Read + Seek),
        committed_frames: u32,
        boundaries: Option<&[u32]>,
    ) -> Result<Option<Segment>> {
        ensure!(
            committed_frames >= self.frames,
            "SQLite WAL reset before capture."
        );
        input.seek(SeekFrom::Start(0))?;
        let mut header = [0; WAL_HEADER];
        input.read_exact(&mut header)?;
        ensure!(
            header == self.header,
            "SQLite WAL changed generation before capture."
        );
        let pending = committed_frames - self.frames;
        if pending == 0 {
            return Ok(None);
        }
        ensure!(
            encoded_bytes(self.page_size, pending, boundaries.map_or(1, <[u32]>::len))
                <= MAX_SEGMENT_BYTES as u64,
            "SQLite WAL capture exceeds the segment limit."
        );
        let stride = FRAME_HEADER as u64 + u64::from(self.page_size);
        input.seek(SeekFrom::Start(
            WAL_HEADER as u64 + u64::from(self.frames) * stride,
        ))?;

        let mut checksum = self.checksum;
        let mut commits = Vec::new();
        let mut pages: Vec<Page> = Vec::new();
        let mut padding_marker = None;
        for index in self.frames + 1..=committed_frames {
            let mut frame = [0; FRAME_HEADER];
            input.read_exact(&mut frame)?;
            ensure!(
                frame[8..16] == header[16..24],
                "SQLite WAL frame belongs to a different generation."
            );
            let number = be(&frame[..4]);
            ensure!(number != 0, "SQLite WAL frame names page zero.");
            let mut content = vec![0; self.page_size as usize];
            input.read_exact(&mut content)?;
            add_checksum(self.order, &mut checksum, &frame[..8]);
            add_checksum(self.order, &mut checksum, &content);
            ensure!(
                checksum == [be(&frame[16..20]), be(&frame[20..24])],
                "SQLite WAL frame checksum does not match."
            );
            let database_pages = be(&frame[4..8]);
            let ends_commit = if let Some(boundaries) = boundaries {
                let reported = boundaries.get(commits.len()) == Some(&index);
                // SQLite can repeat the last frame to pad a commit to a sector boundary.
                if let Some(marker) = padding_marker {
                    let previous = pages.last().expect("commit frame");
                    ensure!(
                        database_pages == marker
                            && number == previous.number
                            && content == previous.content,
                        "SQLite WAL commit marker differs from the reported boundaries."
                    );
                }
                ensure!(
                    !reported || database_pages != 0,
                    "SQLite WAL commit marker differs from the reported boundaries."
                );
                padding_marker = (database_pages != 0 && !reported).then_some(database_pages);
                reported
            } else {
                database_pages != 0
            };
            pages.push(Page { number, content });
            if ends_commit {
                commits.push(Commit {
                    database_pages,
                    pages: std::mem::take(&mut pages),
                });
            }
        }
        ensure!(
            pages.is_empty(),
            "SQLite WAL capture must end at a commit marker."
        );
        ensure!(
            encoded_bytes(self.page_size, pending, commits.len()) <= MAX_SEGMENT_BYTES as u64,
            "SQLite WAL capture exceeds the segment limit."
        );
        self.checksum = checksum;
        self.frames = committed_frames;
        Ok(Some(Segment {
            page_size: self.page_size,
            commits,
        }))
    }
}

struct Page {
    number: u32,
    content: Vec<u8>,
}

struct Commit {
    database_pages: u32,
    pages: Vec<Page>,
}

pub struct Segment {
    page_size: u32,
    commits: Vec<Commit>,
}

impl Segment {
    pub fn commit_count(&self) -> u32 {
        self.commits.len() as u32
    }

    pub(super) fn encode(&self) -> Vec<u8> {
        let frames = self
            .commits
            .iter()
            .map(|commit| commit.pages.len() as u32)
            .sum();
        let mut bytes =
            Vec::with_capacity(encoded_bytes(self.page_size, frames, self.commits.len()) as usize);
        bytes.extend(MAGIC);
        bytes.extend(self.page_size.to_be_bytes());
        bytes.extend(self.commit_count().to_be_bytes());
        for commit in &self.commits {
            bytes.extend(commit.database_pages.to_be_bytes());
            bytes.extend((commit.pages.len() as u32).to_be_bytes());
            for page in &commit.pages {
                bytes.extend(page.number.to_be_bytes());
                bytes.extend(&page.content);
            }
        }
        bytes
    }

    pub(super) fn decode(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= MAX_SEGMENT_BYTES && bytes.starts_with(MAGIC),
            "Invalid SQLite WAL segment format."
        );
        let mut reader = Cursor::new(&bytes[8..]);
        let page_size = read_number(&mut reader)?;
        ensure!(
            page_size_valid(page_size),
            "Invalid SQLite segment page size."
        );
        let count = read_number(&mut reader)?;
        ensure!(count != 0, "SQLite WAL segment contains no commits.");
        let mut commits = Vec::new();
        for _ in 0..count {
            let database_pages = read_number(&mut reader)?;
            let frame_count = read_number(&mut reader)?;
            ensure!(
                database_pages != 0 && frame_count != 0,
                "Invalid commit boundary in SQLite segment."
            );
            let remaining = reader.get_ref().len() as u64 - reader.position();
            ensure!(
                u64::from(frame_count) * (4 + u64::from(page_size)) <= remaining,
                "Incomplete SQLite WAL segment."
            );
            let mut pages = Vec::new();
            for _ in 0..frame_count {
                let number = read_number(&mut reader)?;
                ensure!(number != 0, "SQLite WAL segment names page zero.");
                let mut content = vec![0; page_size as usize];
                reader.read_exact(&mut content)?;
                pages.push(Page { number, content });
            }
            commits.push(Commit {
                database_pages,
                pages,
            });
        }
        ensure!(
            reader.position() == (bytes.len() - 8) as u64,
            "SQLite WAL segment has trailing bytes."
        );
        Ok(Self { page_size, commits })
    }

    /// Applies full commits to a private, unopened image.
    pub fn apply(&self, image: &mut File) -> Result<()> {
        image.seek(SeekFrom::Start(0))?;
        let mut header = [0; 18];
        image.read_exact(&mut header)?;
        ensure!(
            &header[..16] == b"SQLite format 3\0",
            "Snapshot is not a SQLite database."
        );
        let encoded = u16::from_be_bytes([header[16], header[17]]);
        let page_size = if encoded == 1 {
            65536
        } else {
            u32::from(encoded)
        };
        ensure!(
            self.page_size == page_size,
            "SQLite WAL segment page size differs from the snapshot."
        );
        for commit in &self.commits {
            for page in &commit.pages {
                if page.number <= commit.database_pages {
                    image.seek(SeekFrom::Start(
                        u64::from(page.number - 1) * u64::from(page_size),
                    ))?;
                    image.write_all(&page.content)?;
                }
            }
            image.set_len(u64::from(commit.database_pages) * u64::from(page_size))?;
        }
        Ok(())
    }
}

fn read_number(reader: &mut impl Read) -> Result<u32> {
    let mut bytes = [0; 4];
    reader
        .read_exact(&mut bytes)
        .context("Incomplete SQLite WAL segment.")?;
    Ok(u32::from_be_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use std::cell::Cell;

    thread_local! {
        static FRAMES: Cell<u32> = const { Cell::new(0) };
    }

    #[test]
    fn plans_segments_at_the_exact_encoded_limit() -> Result<()> {
        let cursor = WalCursor {
            header: [0; WAL_HEADER],
            order: ByteOrder::Little,
            checksum: [0; 2],
            frames: 10,
            page_size: 512,
        };
        assert!(cursor.plan_segments(&[])?.is_empty());
        assert!(cursor.plan_segments(&[10]).is_err());
        assert!(cursor.plan_segments(&[11, 12, 11]).is_err());
        assert!(cursor.plan_segments(&[11, 11]).is_err());

        let mut boundaries: Vec<_> = (11..=132).collect();
        let last = 130_064;
        boundaries.push(last - 1);
        assert_eq!(cursor.plan_segments(&boundaries)?, [&boundaries[..]]);
        boundaries[122] = last;
        assert_eq!(encoded_bytes(512, last - 10, 123), MAX_SEGMENT_BYTES as u64);
        assert_eq!(cursor.plan_segments(&boundaries)?, [&boundaries[..]]);
        boundaries[122] = last + 1;
        assert_eq!(
            cursor.plan_segments(&boundaries)?,
            [&boundaries[..122], &boundaries[122..]]
        );
        assert!(cursor.plan_segments(&[11, last + 3]).is_err());
        Ok(())
    }

    #[test]
    fn captures_only_complete_commits_and_rejects_reset_or_corruption() -> Result<()> {
        let root = std::env::temp_dir().join(format!("konae-wal-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root = Scratch(root);
        let path = root.0.join("source.sqlite");
        let db = Connection::open(format!("file:{}?psow=0", path.display()))?;
        db.execute_batch("PRAGMA page_size=512; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; CREATE TABLE items(value INTEGER); PRAGMA wal_checkpoint(TRUNCATE);")?;
        let restored = root.0.join("restored.sqlite");
        std::fs::copy(&path, &restored)?;
        db.wal_hook(Some(|_, frames| {
            FRAMES.set(frames as u32);
            Ok(())
        }));
        db.execute("INSERT INTO items VALUES (17)", [])?;
        let frames = FRAMES.get();
        let wal_path = root.0.join("source.sqlite-wal");
        let bytes = std::fs::read(&wal_path)?;
        let mut wal = Cursor::new(bytes.clone());
        let mut reader = WalCursor::open(&mut wal)?;
        let mut invalid = bytes;
        invalid[WAL_HEADER + FRAME_HEADER] ^= 1;
        assert!(reader.capture(&mut Cursor::new(invalid), frames).is_err());
        let first = reader
            .capture(&mut wal, frames)?
            .context("Missing first commit.")?;
        assert_eq!(first.commit_count(), 1);
        assert!(reader.capture(&mut wal, frames)?.is_none());

        db.execute_batch(
            "PRAGMA synchronous=FULL; BEGIN; INSERT INTO items VALUES (42); ROLLBACK;",
        )?;
        db.execute("INSERT INTO items VALUES (99)", [])?;
        let second_boundary = FRAMES.get();
        db.execute("INSERT INTO items VALUES (100)", [])?;
        let third_boundary = FRAMES.get();
        let mut wal = File::open(&wal_path)?;
        let raw_markers = reader
            .clone()
            .capture(&mut wal, third_boundary)?
            .context("Missing WAL frames.")?
            .commit_count();
        assert!(raw_markers > 2);
        assert!(reader.capture_commits(&mut wal, &[third_boundary]).is_err());
        assert!(
            reader
                .capture_commits(&mut wal, &[second_boundary, third_boundary + 1])
                .is_err()
        );
        let next = reader.capture_commits(&mut wal, &[second_boundary, third_boundary])?;
        assert_eq!(next.commit_count(), 2);
        assert_eq!(
            next.encode().len() as u64,
            encoded_bytes(reader.page_size, third_boundary - frames, 2)
        );
        db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        db.execute("INSERT INTO items VALUES (123)", [])?;
        assert!(
            reader
                .capture(&mut File::open(&wal_path)?, FRAMES.get())
                .is_err()
        );

        let mut image = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&restored)?;
        for segment in [first, next] {
            let bytes = segment.encode();
            assert!(Segment::decode(&bytes[..bytes.len() - 1]).is_err());
            Segment::decode(&bytes)?.apply(&mut image)?;
        }
        drop(image);
        let recovered = Connection::open(&restored)?;
        let check: String = recovered.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        assert_eq!(check, "ok");
        let mut query = recovered.prepare("SELECT value FROM items ORDER BY value")?;
        let rows = query
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<i64>>>()?;
        assert_eq!(rows, [17, 99, 100]);
        Ok(())
    }
}
