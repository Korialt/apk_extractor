use crate::command::Task;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::{
    collections::HashMap,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    sync::Mutex,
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
    parse_size(&text)
}

fn parse_size(text: &str) -> Result<u64, String> {
    text.trim()
        .parse::<u64>()
        .ok()
        .filter(|v| *v > 0 && *v <= 64 * 1024 * 1024 * 1024)
        .ok_or_else(|| "设备返回的 APK 文件大小无效".into())
}

pub fn sizes(task: &Task<'_>, serial: &str, paths: &[String]) -> Result<Vec<u64>, String> {
    let mut sizes = Vec::with_capacity(paths.len());
    // 路径已由 parse_paths 确认只含安装目录允许的字符。分批避免长命令行。
    for group in paths.chunks(16) {
        let mut args = vec!["shell", "stat", "-c", "%s"];
        args.extend(group.iter().map(String::as_str));
        let text = task.adb(serial, &args)?;
        if text.lines().count() != group.len() {
            return Err("设备返回的 APK 文件数量不符，请重新扫描。".into());
        }
        for line in text.lines() {
            sizes.push(parse_size(line)?);
        }
    }
    Ok(sizes)
}

// exec-out 不保证返回远端退出码。只有命令成功时才写入结束标识，失败数据不能作为 ZIP 内容。
const END: &str = "APK.OK!";
const PROBE: &str = r"printf '\000\012\015\032\177\200\377\015\012'";
const EXPECTED: &[u8] = b"\0\n\r\x1a\x7f\x80\xff\r\n";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Binary,
    Base64,
}

impl Mode {
    fn command(self, source: &str) -> String {
        match self {
            Self::Binary => format!("{source} 2>/dev/null && printf '{END}'"),
            Self::Base64 => format!("({source} 2>/dev/null && printf '{END}') | base64"),
        }
    }

    fn decode(self, mut data: Vec<u8>, expected: usize) -> Result<Vec<u8>, String> {
        if self == Self::Base64 {
            data.retain(|byte| !byte.is_ascii_whitespace());
            data = STANDARD
                .decode(&data)
                .map_err(|e| format!("Base64 数据无效：{e}"))?;
        }
        if !data.ends_with(END.as_bytes()) {
            return Err(format!(
                "未收到读取成功标记，预期 {expected} 字节，收到 {} 字节（含协议数据）",
                data.len()
            ));
        }
        let received = data.len() - END.len();
        if received != expected {
            return Err(format!("预期 {expected} 字节，实际 {received} 字节"));
        }
        data.truncate(received);
        Ok(data)
    }

    fn read(
        self,
        task: &Task<'_>,
        serial: &str,
        source: &str,
        size: usize,
        stats: &mut Transfer,
    ) -> Result<Vec<u8>, String> {
        let cmd = self.command(source);
        let args: &[&str] = match self {
            Self::Binary => &["-s", serial, "exec-out", &cmd],
            Self::Base64 => &["-s", serial, "shell", "-T", &cmd],
        };
        // 允许检测换行扩展并容纳 Base64 换行。最终按解码后的精确长度校验。
        let data = task.run(Path::new("adb"), args, size * 2 + 4096)?;
        stats.bytes += data.len() as u64;
        self.decode(data, size)
    }
}

#[derive(Default)]
pub struct Transfer {
    pub bytes: u64,
    pub notice: Option<String>,
    decoded: u64,
}

#[derive(Default)]
pub struct Transport {
    mode: Mutex<Option<Mode>>,
}

impl Transport {
    fn select(&self, task: &Task<'_>, serial: &str, stats: &mut Transfer) -> Result<Mode, String> {
        let mut state = self.mode.lock().map_err(|_| "传输状态异常")?;
        if let Some(mode) = *state {
            return Ok(mode);
        }
        let mut probe = |mode: Mode| -> Result<(), String> {
            let data = mode.read(task, serial, PROBE, EXPECTED.len(), stats)?;
            if data != EXPECTED {
                return Err("二进制测试字节不一致".into());
            }
            Ok(())
        };
        match probe(Mode::Binary) {
            Ok(()) => {
                *state = Some(Mode::Binary);
                Ok(Mode::Binary)
            }
            Err(binary_error) => {
                task.check()?;
                probe(Mode::Base64)
                    .map_err(|e| format!("二进制检测失败：{binary_error}，Base64 检测失败：{e}"))?;
                *state = Some(Mode::Base64);
                stats.notice = Some(format!(
                    "二进制检测失败：{binary_error}，本次扫描已使用 Base64。"
                ));
                Ok(Mode::Base64)
            }
        }
    }

    pub fn read_page(
        &self,
        task: &Task<'_>,
        serial: &str,
        path: &str,
        offset: u64,
        size: usize,
        stats: &mut Transfer,
    ) -> Result<Vec<u8>, String> {
        if stats.decoded + size as u64 > MAX_TRANSFER {
            return Err("应用及其分包的图标读取超过 96 MiB 限额".into());
        }
        let mode = self.select(task, serial, stats)?;
        let source = dd_command(path, offset, size)?;
        let bytes = match mode.read(task, serial, &source, size, stats) {
            Ok(bytes) => bytes,
            Err(reason) if mode == Mode::Binary => {
                task.check()?;
                let data = Mode::Base64
                    .read(task, serial, &source, size, stats)
                    .map_err(|e| {
                        format!("偏移 {offset} 二进制读取失败：{reason}，Base64 重试失败：{e}")
                    })?;
                *self.mode.lock().map_err(|_| "传输状态异常")? = Some(Mode::Base64);
                stats.notice = Some(format!(
                    "偏移 {offset} 二进制读取失败：{reason}，Base64 重试成功，后续使用兼容传输。"
                ));
                data
            }
            Err(e) => return Err(format!("偏移 {offset} Base64 读取失败：{e}")),
        };
        stats.decoded += bytes.len() as u64;
        Ok(bytes)
    }
}

fn dd_command(path: &str, offset: u64, size: usize) -> Result<String, String> {
    if path.contains('\'') || path.contains('\0') || path.contains('\n') || path.contains('\r') {
        return Err("不支持的读取路径".into());
    }
    if !offset.is_multiple_of(PAGE) || size == 0 || size as u64 > 8 * PAGE {
        return Err("APK 读取范围无效".into());
    }
    Ok(format!(
        "dd if='{path}' bs={PAGE} skip={} count={}",
        offset / PAGE,
        (size as u64).div_ceil(PAGE)
    ))
}

#[cfg(all(test, feature = "sdk-tests", unix))]
pub fn read_local_page(
    task: &Task<'_>,
    path: &str,
    offset: u64,
    size: usize,
) -> Result<Vec<u8>, String> {
    let command = Mode::Binary.command(&dd_command(path, offset, size)?);
    let data = task.run(Path::new("sh"), &["-c", &command], size + END.len())?;
    Mode::Binary.decode(data, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_or_truncated_frames_are_rejected() {
        assert!(Mode::Binary.decode(b"abc".to_vec(), 3).is_err());
        assert!(Mode::Binary.decode(b"abcAPK.OK!".to_vec(), 2).is_err());
        assert!(Mode::Binary.decode(b"abAPK.OK!".to_vec(), 3).is_err());
        assert!(Mode::Base64.decode(b"%%%".to_vec(), 3).is_err());
        assert!(dd_command("a'b", 0, 64).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn real_shell_preserves_probe_and_all_reported_tail_lengths() {
        let root = crate::tests::TestDir::new();
        let task = Task::new(15);
        for mode in [Mode::Binary, Mode::Base64] {
            let run = |source: &str, len: usize| {
                let cmd = mode.command(source);
                let data = task
                    .run(Path::new("sh"), &["-c", &cmd], len * 2 + 4096)
                    .unwrap();
                mode.decode(data, len).unwrap()
            };
            assert_eq!(run(PROBE, EXPECTED.len()), EXPECTED);
            for tail in [75173, 96381, 225835, PAGE as usize] {
                let file = root.0.join(format!("resource {mode:?}-{tail}"));
                let bytes: Vec<u8> = (0u8..=255).cycle().take(PAGE as usize + tail).collect();
                std::fs::write(&file, &bytes).unwrap();
                let cmd = dd_command(file.to_str().unwrap(), PAGE, tail).unwrap();
                assert_eq!(run(&cmd, tail), bytes[PAGE as usize..]);
            }
        }
    }
}
