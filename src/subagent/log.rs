//! 限量增量读取当前 agy 会话的本地日志，不保留原始内容或思考文本。

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

use serde_json::Value;

const ANCHOR_BYTES: usize = 64;

#[derive(Debug, Default)]
pub(super) struct Cursor {
    offset: u64,
    tail: Vec<u8>,
    oversized: bool,
    /// 记录当前 `offset` 之前最多 64 字节尾部锚点，用于识别日志原地改写或原子替换。
    anchor: Vec<u8>,
    last_modified: Option<SystemTime>,
    #[cfg(unix)]
    last_inode: Option<(u64, u64)>,
}

impl Cursor {
    /// 【子代理】【读取日志】仅从 `root` 下的固定会话文件增量读取新字节（单拍上限 128 KiB），返回已完整写入的 JSON 行。
    pub fn read(&mut self, root: &Path, session: &str) -> Vec<Value> {
        self.read_bounded(root, session, 128 * 1024)
    }

    /// 【子代理】【全量追平日志】在恢复历史会话时一次追平最多 `max_bytes` 字节日志，避免大日志耗时多拍才同步状态。
    pub fn read_bounded(&mut self, root: &Path, session: &str, max_bytes: u64) -> Vec<Value> {
        let Some(path) = crate::paths::agy_transcript_path(root, session) else {
            return Vec::new();
        };
        // 1. 根目录由调用方规范化，拒绝指向其他会话或非普通文件的链接
        if path.canonicalize().ok().as_deref() != Some(path.as_path()) || !path.is_file() {
            return Vec::new();
        }
        let Ok(mut file) = File::open(path) else {
            return Vec::new();
        };
        let Ok(meta) = file.metadata() else {
            return Vec::new();
        };
        let file_len = meta.len();
        let modified = meta.modified().ok();
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            Some((meta.dev(), meta.ino()))
        };

        // 2. 检测文件截断、原子重命名或原地改写（例如将某步状态从 RUNNING 原地改写为 CANCELED/DONE）
        let mut rewritten = file_len < self.offset;
        #[cfg(unix)]
        if !rewritten && self.last_inode.is_some() && self.last_inode != inode {
            rewritten = true;
        }
        let mtime_changed = self.last_modified.is_some() && self.last_modified != modified;
        if !rewritten && self.offset > 0 {
            if file_len == self.offset && mtime_changed {
                // 等长写入不会增加字节数，但修改时间变化意味着历史内容被原地改写
                rewritten = true;
            } else if !self.anchor.is_empty() {
                let anchor_start = self.offset.saturating_sub(self.anchor.len() as u64);
                let mut probe = vec![0u8; self.anchor.len()];
                let anchor_ok = file.seek(SeekFrom::Start(anchor_start)).is_ok()
                    && file.read_exact(&mut probe).is_ok()
                    && probe == self.anchor;
                if !anchor_ok {
                    rewritten = true;
                }
            }
        }
        if rewritten {
            *self = Self::default();
        }
        if file_len == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            self.last_modified = modified;
            #[cfg(unix)]
            {
                self.last_inode = inode;
            }
            return Vec::new();
        }
        let mut bytes = Vec::new();
        if file.take(max_bytes).read_to_end(&mut bytes).is_err() {
            return Vec::new();
        }
        if !bytes.is_empty() {
            self.update_anchor(&bytes);
            self.offset += bytes.len() as u64;
        }
        self.last_modified = modified;
        #[cfg(unix)]
        {
            self.last_inode = inode;
        }
        let mut rows = Vec::new();
        // 3. 保留末尾半行；跳过异常大行而不影响下一条记录
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if !self.oversized && self.tail.len() + part.len() <= 1024 * 1024 {
                self.tail.extend_from_slice(part);
            } else {
                self.oversized = true;
                self.tail.clear();
            }
            if part.last() == Some(&b'\n') {
                if !self.oversized
                    && let Ok(row) = serde_json::from_slice(&self.tail)
                {
                    rows.push(row);
                }
                self.tail.clear();
                self.oversized = false;
            }
        }
        rows
    }

    /// 维护紧邻 `self.offset` 之前的至多 `ANCHOR_BYTES` 字节窗口。
    fn update_anchor(&mut self, newly_read: &[u8]) {
        if newly_read.len() >= ANCHOR_BYTES {
            self.anchor.clear();
            self.anchor
                .extend_from_slice(&newly_read[newly_read.len() - ANCHOR_BYTES..]);
            return;
        }
        let total = self.anchor.len() + newly_read.len();
        if total > ANCHOR_BYTES {
            self.anchor.drain(..total - ANCHOR_BYTES);
        }
        self.anchor.extend_from_slice(newly_read);
    }
}
