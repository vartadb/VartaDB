//! Encrypted spill-to-disk external merge-sort for large P2 queries (`M10-03`).

use std::cmp::Ordering;
use std::collections::{BTreeMap, BinaryHeap};
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use varta_security::{AeadCipher, EncryptionKey};
use varta_storage::format::{
    decode_frame_with_version, encode_frame_with_version, FrameRead, FORMAT_VERSION_V2,
    MAGIC_SEGMENT,
};
use varta_types::{
    from_canonical_json_str, to_canonical_json_string, IndexKey, Limits, Result, Value, VartaError,
};

const MAX_SPILL_FRAME_BYTES: usize = 16 * 1024 * 1024;
type SpillRow = (IndexKey, String, BTreeMap<String, Value>);

#[derive(Debug)]
struct SpillRunItem {
    key: IndexKey,
    tie_id: String,
    row: BTreeMap<String, Value>,
    run_idx: usize,
    desc: bool,
}

impl PartialEq for SpillRunItem {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key && self.tie_id == other.tie_id && self.run_idx == other.run_idx
    }
}

impl Eq for SpillRunItem {}

impl Ord for SpillRunItem {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse order for BinaryHeap (min-heap behavior).
        let primary = if self.desc {
            self.key.cmp(&other.key)
        } else {
            other.key.cmp(&self.key)
        };
        primary
            .then_with(|| other.tie_id.cmp(&self.tie_id))
            .then_with(|| other.run_idx.cmp(&self.run_idx))
    }
}

impl PartialOrd for SpillRunItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Encrypted external merge-sorter for query pipelines exceeding `max_sort_memory_bytes`.
#[derive(Debug)]
pub struct EncryptedSpillSorter {
    spill_dir: PathBuf,
    key: EncryptionKey,
    desc: bool,
    run_paths: Vec<PathBuf>,
    current_run: Vec<SpillRow>,
    current_bytes: usize,
    max_memory_bytes: usize,
    limits: Limits,
}

impl EncryptedSpillSorter {
    /// Creates a new encrypted spill sorter under `spill_dir` with an ephemeral or provided key.
    pub fn new(
        spill_dir: impl AsRef<Path>,
        key: EncryptionKey,
        desc: bool,
        max_memory_bytes: usize,
        limits: Limits,
    ) -> Result<Self> {
        let dir = spill_dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir).map_err(|e| {
            VartaError::storage_error(format!(
                "failed to create spill directory '{}': {e}",
                dir.display()
            ))
        })?;
        Ok(Self {
            spill_dir: dir,
            key,
            desc,
            run_paths: Vec::new(),
            current_run: Vec::new(),
            current_bytes: 0,
            max_memory_bytes,
            limits,
        })
    }

    /// Pushes a row into the sorter, spilling an encrypted sorted run when memory exceeds budget.
    pub fn push(
        &mut self,
        key: IndexKey,
        tie_id: String,
        row: BTreeMap<String, Value>,
        est_bytes: usize,
    ) -> Result<()> {
        self.current_run.push((key, tie_id, row));
        self.current_bytes = self.current_bytes.saturating_add(est_bytes);
        if self.current_bytes >= self.max_memory_bytes {
            self.spill_current_run()?;
        }
        Ok(())
    }

    fn spill_current_run(&mut self) -> Result<()> {
        if self.current_run.is_empty() {
            return Ok(());
        }
        let desc = self.desc;
        self.current_run.sort_by(|a, b| {
            let ord = if desc { b.0.cmp(&a.0) } else { a.0.cmp(&b.0) };
            ord.then_with(|| a.1.cmp(&b.1))
        });

        let run_path = self
            .spill_dir
            .join(format!("spill_run_{}.vdb", self.run_paths.len()));
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&run_path)
            .map_err(|e| {
                VartaError::storage_error(format!(
                    "failed to create spill run '{}': {e}",
                    run_path.display()
                ))
            })?;
        let mut writer = BufWriter::new(file);
        let cipher = AeadCipher::new(&self.key);

        for (idx, (_, _, row)) in self.current_run.drain(..).enumerate() {
            let obj = Value::Object(row);
            let json = to_canonical_json_string(&obj)?;
            let frame = encode_frame_with_version(
                MAGIC_SEGMENT,
                FORMAT_VERSION_V2,
                idx as u64 + 1,
                json.as_bytes(),
                MAX_SPILL_FRAME_BYTES,
                Some(&cipher),
            )?;
            writer
                .write_all(&frame)
                .map_err(|e| VartaError::storage_error(format!("spill write failed: {e}")))?;
        }
        writer
            .flush()
            .map_err(|e| VartaError::storage_error(format!("spill flush failed: {e}")))?;
        self.run_paths.push(run_path);
        self.current_bytes = 0;
        Ok(())
    }

    /// Merges all in-memory and encrypted spilled runs in sorted order, honoring `limit`.
    pub fn finish(
        mut self,
        sort_field: &str,
        limit: Option<usize>,
    ) -> Result<Vec<BTreeMap<String, Value>>> {
        let desc = self.desc;
        if self.run_paths.is_empty() {
            self.current_run.sort_by(|a, b| {
                let ord = if desc { b.0.cmp(&a.0) } else { a.0.cmp(&b.0) };
                ord.then_with(|| a.1.cmp(&b.1))
            });
            let mut rows: Vec<BTreeMap<String, Value>> =
                self.current_run.drain(..).map(|(_, _, r)| r).collect();
            if let Some(lim) = limit {
                rows.truncate(lim);
            }
            return Ok(rows);
        }

        self.spill_current_run()?;

        let mut readers: Vec<BufReader<File>> = Vec::with_capacity(self.run_paths.len());
        for path in &self.run_paths {
            let f = File::open(path).map_err(|e| {
                VartaError::storage_error(format!(
                    "failed opening spill run '{}': {e}",
                    path.display()
                ))
            })?;
            readers.push(BufReader::new(f));
        }

        let cipher = AeadCipher::new(&self.key);
        let mut heap = BinaryHeap::new();
        for (idx, reader) in readers.iter_mut().enumerate() {
            if let Some((key, tie_id, row)) =
                read_next_spill_row(reader, sort_field, &cipher, &self.limits)?
            {
                heap.push(SpillRunItem {
                    key,
                    tie_id,
                    row,
                    run_idx: idx,
                    desc,
                });
            }
        }

        let mut out = Vec::new();
        while let Some(item) = heap.pop() {
            let run_idx = item.run_idx;
            out.push(item.row);
            if limit.is_some_and(|l| out.len() >= l) {
                break;
            }
            if let Some((key, tie_id, row)) =
                read_next_spill_row(&mut readers[run_idx], sort_field, &cipher, &self.limits)?
            {
                heap.push(SpillRunItem {
                    key,
                    tie_id,
                    row,
                    run_idx,
                    desc,
                });
            }
        }

        Ok(out)
    }
}

impl Drop for EncryptedSpillSorter {
    fn drop(&mut self) {
        for path in &self.run_paths {
            let _ = fs::remove_file(path);
        }
    }
}

fn read_next_spill_row(
    reader: &mut BufReader<File>,
    sort_field: &str,
    cipher: &AeadCipher,
    limits: &Limits,
) -> Result<Option<SpillRow>> {
    match decode_frame_with_version(
        reader,
        MAGIC_SEGMENT,
        FORMAT_VERSION_V2,
        MAX_SPILL_FRAME_BYTES,
        Some(cipher),
    )? {
        FrameRead::Ok { payload, .. } => {
            let s = std::str::from_utf8(&payload)
                .map_err(|_| VartaError::corruption("spill frame is not valid UTF-8"))?;
            let val = from_canonical_json_str(s, limits)?;
            let Value::Object(row) = val else {
                return Err(VartaError::corruption("spill row is not a JSON object"));
            };
            let key = match row.get(sort_field) {
                None => IndexKey::Missing,
                Some(v) => v.to_index_key()?,
            };
            let tie_id = match row.get("_id") {
                Some(Value::String(id)) => id.clone(),
                _ => String::new(),
            };
            Ok(Some((key, tie_id, row)))
        }
        FrameRead::Eof => Ok(None),
        FrameRead::TornTrailingWrite => Err(VartaError::corruption("truncated spill frame")),
    }
}
