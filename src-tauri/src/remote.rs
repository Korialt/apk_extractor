use crate::command::Task;
use std::{
    collections::HashMap,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

const PAGE: u64 = 256 * 1024;
const MAX_TRANSFER: u64 = 96 * 1024 * 1024;

// 只保留本次应用解析访问的页。连续访问资源表时合并至多 8 页，分散的 ZIP 定位只读一页。
pub struct ApkReader<F> {
    length: u64,
    position: u64,
    pages: HashMap<u64, Vec<u8>>,
    read_range: F,
    next_page: Option<u64>,
    pub transferred: u64,
}

impl<F> ApkReader<F>
where
    F: FnMut(u64, usize) -> Result<Vec<u8>, String>,
{
    pub fn new(length: u64, read_range: F) -> Self {
        Self {
            length,
            position: 0,
            pages: HashMap::new(),
            read_range,
            next_page: None,
            transferred: 0,
        }
    }

    fn fetch(&mut self, first: u64) -> io::Result<()> {
        let mut count = 1;
        if self.next_page == Some(first) {
            while count < 8
                && (first + count) * PAGE < self.length
                && !self.pages.contains_key(&(first + count))
            {
                count += 1;
            }
        }
        let offset = first * PAGE;
        let size = (self.length - offset).min(count * PAGE);
        if self.transferred + size > MAX_TRANSFER {
            return Err(io::Error::other("应用资源读取超过 96 MiB 限额"));
        }
        let data = (self.read_range)(offset, size as usize).map_err(io::Error::other)?;
        self.transferred += data.len() as u64;
        if data.len() != size as usize {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "APK 分段长度不符，请重新扫描。",
            ));
        }
        for (index, bytes) in data.chunks(PAGE as usize).enumerate() {
            self.pages.insert(first + index as u64, bytes.to_vec());
        }
        self.next_page = Some(first + count);
        Ok(())
    }
}

impl<F> Read for ApkReader<F>
where
    F: FnMut(u64, usize) -> Result<Vec<u8>, String>,
{
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() || self.position >= self.length {
            return Ok(0);
        }
        let page = self.position / PAGE;
        if !self.pages.contains_key(&page) {
            self.fetch(page)?;
        }
        let bytes = &self.pages[&page][(self.position % PAGE) as usize..];
        let count = bytes.len().min(output.len());
        output[..count].copy_from_slice(&bytes[..count]);
        self.position += count as u64;
        Ok(count)
    }
}

impl<F> Seek for ApkReader<F> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.position = match from {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.length.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "无效的 APK 偏移量"))?;
        Ok(self.position)
    }
}

pub fn file_size(task: &Task<'_>, serial: &str, path: &str) -> Result<u64, String> {
    let text = task.adb(serial, &["shell", "stat", "-c", "%s", path])?;
    text.trim()
        .parse::<u64>()
        .ok()
        .filter(|v| *v > 0 && *v <= 64 * 1024 * 1024 * 1024)
        .ok_or_else(|| "设备返回的 APK 文件大小无效".into())
}

// shell -T 不分配终端。保持二进制输出与 dd 的标准错误分离，避免图标和资源表被转码。
pub fn read_page(
    task: &Task<'_>,
    serial: &str,
    path: &str,
    offset: u64,
    size: usize,
) -> Result<Vec<u8>, String> {
    let [input, block, skip, count] = dd_args(path, offset, size);
    task.run(
        Path::new("adb"),
        &[
            "-s", serial, "shell", "-T", "dd", &input, &block, &skip, &count,
        ],
        size,
    )
}

pub fn dd_args(path: &str, offset: u64, size: usize) -> [String; 4] {
    [
        format!("if={path}"),
        format!("bs={PAGE}"),
        format!("skip={}", offset / PAGE),
        format!("count={}", (size as u64).div_ceil(PAGE)),
    ]
}
