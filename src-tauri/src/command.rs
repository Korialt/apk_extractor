use std::{
    io::{self, BufRead, BufReader, Read},
    path::Path,
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub const PAUSED: &str = "导出期间暂停读取图标";
pub const CANCELLED: &str = "扫描已停止";
const TEXT_LIMIT: usize = 8 * 1024 * 1024;

pub struct Task<'a> {
    deadline: Instant,
    stop: Option<&'a AtomicBool>,
    pause: Option<&'a AtomicBool>,
}

impl<'a> Task<'a> {
    pub fn new(seconds: u64) -> Self {
        Self {
            deadline: Instant::now() + Duration::from_secs(seconds),
            stop: None,
            pause: None,
        }
    }

    pub fn cancellable(mut self, stop: &'a AtomicBool, pause: Option<&'a AtomicBool>) -> Self {
        self.stop = Some(stop);
        self.pause = pause;
        self
    }

    pub fn check(&self) -> Result<(), String> {
        if self.stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(CANCELLED.into());
        }
        if self.pause.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(PAUSED.into());
        }
        if Instant::now() >= self.deadline {
            return Err("操作超时，请检查设备连接。".into());
        }
        Ok(())
    }

    pub fn text(&self, program: &Path, args: &[&str]) -> Result<String, String> {
        let data = self.run(program, args, TEXT_LIMIT)?;
        String::from_utf8(data).map_err(|_| format!("{} 返回了无效文本。", program.display()))
    }

    pub fn adb(&self, serial: &str, args: &[&str]) -> Result<String, String> {
        self.text(Path::new("adb"), &[&["-s", serial][..], args].concat())
    }

    pub fn run(&self, program: &Path, args: &[&str], limit: usize) -> Result<Vec<u8>, String> {
        self.timed_run(program, args, limit).map(|(data, _)| data)
    }

    pub fn timed_shell(&self, serial: &str, script: &str) -> Result<(String, Duration), String> {
        let (data, first) = self.timed_run(
            Path::new("adb"),
            &["-s", serial, "shell", script],
            TEXT_LIMIT,
        )?;
        Ok((
            String::from_utf8(data).map_err(|_| "设备返回了无效文本")?,
            first,
        ))
    }

    fn timed_run(
        &self,
        program: &Path,
        args: &[&str],
        limit: usize,
    ) -> Result<(Vec<u8>, Duration), String> {
        let start = Instant::now();
        self.check()?;
        let mut command = Command::new(program);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let name = program.display();
        let mut child = command
            .spawn()
            .map_err(|e| format!("无法启动 {name}：{e}"))?;
        let stdout = child.stdout.take().expect("已配置标准输出管道");
        let stderr = child.stderr.take().expect("已配置错误输出管道");

        // 两条管道必须同时排空，否则大资源或持续输出的 adb pull 会阻塞子进程。
        thread::scope(|scope| {
            let out = scope.spawn(move || {
                let mut pipe = BufReader::new(stdout);
                pipe.fill_buf()
                    .map_err(|e| format!("读取命令输出失败：{e}"))?;
                let first = start.elapsed();
                read_limited(pipe, limit).map(|bytes| (bytes, first))
            });
            let err = scope.spawn(move || read_limited(stderr, 256 * 1024));
            let status = loop {
                match self.check().and_then(|_| {
                    child
                        .try_wait()
                        .map_err(|e| format!("等待 {name} 失败：{e}"))
                }) {
                    Ok(Some(status)) => break status,
                    Ok(None) => thread::sleep(Duration::from_millis(5)),
                    Err(reason) => {
                        if let Err(e) = child.kill() {
                            if e.kind() != io::ErrorKind::InvalidInput {
                                return Err(format!("{reason}，终止 {name} 失败：{e}"));
                            }
                        }
                        child.wait().map_err(|e| format!("回收 {name} 失败：{e}"))?;
                        return Err(reason);
                    }
                }
            };
            let (output, first) = out.join().map_err(|_| "读取输出线程异常")??;
            let errors = err.join().map_err(|_| "读取错误信息线程异常")??;
            if !status.success() {
                let message = if errors.is_empty() { &output } else { &errors };
                let detail: String = String::from_utf8_lossy(message)
                    .trim()
                    .chars()
                    .take(500)
                    .collect();
                return Err(format!("{name} 执行失败（{status}）{detail}"));
            }
            Ok((output, first))
        })
    }
}

fn read_limited(pipe: impl Read, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    pipe.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取命令输出失败：{e}"))?;
    if bytes.len() > limit {
        return Err(format!("命令输出超过 {limit} 字节"));
    }
    Ok(bytes)
}
