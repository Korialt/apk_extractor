mod cache;
mod command;
mod device;
mod export;
mod presentation;
mod remote;
#[cfg(test)]
mod tests;
mod xapk;

use command::Task;
use device::{Catalog, Device};
use export::{ExportOptions, ExportResult, Preview, Progress};
use presentation::Presentation;
use serde::Serialize;
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, OnceLock,
    },
};
use tauri::{ipc::Channel, AppHandle, Manager, State};

#[derive(Default)]
struct Scans {
    next: AtomicU32,
    current: Mutex<Option<Arc<Scan>>>,
}

#[derive(Default)]
struct Scan {
    id: u32,
    stopped: AtomicBool,
    exporting: AtomicBool,
    readers: AtomicUsize,
    devices: OnceLock<Vec<Device>>,
    catalog: OnceLock<Catalog>,
    transport: remote::Transport,
    received: AtomicU64,
}

impl Scans {
    fn get(&self, id: u32) -> Result<Arc<Scan>, String> {
        self.current
            .lock()
            .map_err(|_| "扫描状态异常")?
            .as_ref()
            .filter(|s| s.id == id)
            .cloned()
            .ok_or_else(|| "本次扫描已失效。".into())
    }
}

impl Scan {
    fn catalog(&self) -> Result<&Catalog, String> {
        self.catalog.get().ok_or_else(|| "请先扫描应用。".into())
    }
}

fn cache_dir(handle: &AppHandle) -> Result<PathBuf, String> {
    handle
        .path()
        .app_cache_dir()
        .map(|p| p.join("presentations-v1"))
        .map_err(|e| e.to_string())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| format!("后台任务失败：{e}"))?
}

#[tauri::command]
fn begin_scan(state: State<'_, Scans>) -> Result<u32, String> {
    let mut current = state.current.lock().map_err(|_| "扫描状态异常")?;
    if let Some(scan) = current.as_ref() {
        if scan.exporting.load(Ordering::Acquire) {
            return Err("请等待当前导出完成。".into());
        }
        scan.stopped.store(true, Ordering::Release);
    }
    let id = state.next.fetch_add(1, Ordering::Relaxed) + 1;
    *current = Some(Arc::new(Scan {
        id,
        ..Scan::default()
    }));
    Ok(id)
}

#[tauri::command]
fn stop_scan(state: State<'_, Scans>, scan_id: u32) -> Result<(), String> {
    state.get(scan_id)?.stopped.store(true, Ordering::Release);
    Ok(())
}

#[tauri::command]
async fn list_devices(state: State<'_, Scans>, scan_id: u32) -> Result<Vec<Device>, String> {
    let scan = state.get(scan_id)?;
    blocking(move || {
        let devices = device::devices(&Task::new(12).cancellable(&scan.stopped, None))?;
        scan.devices
            .set(devices.clone())
            .map_err(|_| "重复检测设备")?;
        Ok(devices)
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ListResult {
    #[serde(flatten)]
    catalog: Catalog,
    timing: device::ListTiming,
}

#[tauri::command]
async fn scan_apps(
    state: State<'_, Scans>,
    scan_id: u32,
    serial: String,
    user_id: Option<u32>,
) -> Result<ListResult, String> {
    let scan = state.get(scan_id)?;
    blocking(move || {
        if !scan.devices.get().is_some_and(|devices| {
            devices
                .iter()
                .any(|d| d.serial == serial && d.status == "device")
        }) {
            return Err("请选择在线且已授权的设备。".into());
        }
        let task = Task::new(25).cancellable(&scan.stopped, None);
        let (catalog, timing) = Catalog::scan(&task, serial, user_id)?;
        task.check()?;
        scan.catalog
            .set(catalog.clone())
            .map_err(|_| "重复扫描设备")?;
        Ok(ListResult { catalog, timing })
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CachedApp {
    package_name: String,
    #[serde(flatten)]
    presentation: Presentation,
}

#[derive(Serialize)]
struct CacheBatch {
    hits: Vec<CachedApp>,
    warnings: Vec<String>,
    count: usize,
}

#[tauri::command]
async fn cached_apps(
    app: AppHandle,
    state: State<'_, Scans>,
    scan_id: u32,
    offset: usize,
) -> Result<CacheBatch, String> {
    let scan = state.get(scan_id)?;
    blocking(move || {
        let catalog = scan.catalog()?;
        let root = cache_dir(&app)?;
        let mut batch = CacheBatch {
            hits: Vec::new(),
            warnings: Vec::new(),
            count: 0,
        };
        let task = Task::new(15).cancellable(&scan.stopped, None);
        for entry in catalog.apps.iter().skip(offset).take(24) {
            task.check()?;
            batch.count += 1;
            let key = cache::Key::new(catalog, entry);
            match key.read(&root) {
                Ok(Some(presentation)) => batch.hits.push(CachedApp {
                    package_name: entry.package_name.clone(),
                    presentation,
                }),
                Ok(None) => (),
                Err(e) => batch
                    .warnings
                    .push(format!("{} 缓存读取失败：{e}", entry.package_name)),
            }
        }
        Ok(batch)
    })
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Details {
    #[serde(flatten)]
    presentation: Presentation,
    warning: Option<String>,
    transferred: u64,
    notice: Option<String>,
}

fn read_details(
    scan: &Scan,
    root: &Path,
    package: &str,
    transfer: &mut remote::Transfer,
) -> Result<Details, String> {
    let catalog = scan.catalog()?;
    let entry = catalog.app(package)?;
    let task = Task::new(45).cancellable(&scan.stopped, Some(&scan.exporting));
    let mut icons = presentation::Icons::default();
    let mut inspect = |path: &str, base: bool| -> Result<Option<Presentation>, String> {
        task.check()?;
        let size = remote::file_size(&task, &catalog.serial, path)?;
        let mut reader = remote::ApkReader::new(size, |offset, length| {
            scan.transport
                .read_page(&task, &catalog.serial, path, offset, length, transfer)
        });
        let result = icons.inspect(&mut reader, package, base);
        task.check()?;
        result
    };
    let mut image = inspect(&entry.base_apk_path, true)?;
    if image.is_none() {
        // 图标常在密度分包。没有命中基础包时才查询并按需读取分包。
        let paths = catalog.paths(&task, package)?;
        let mut splits: Vec<_> = paths[1..]
            .iter()
            .filter(|p| device::may_contain_icons(p))
            .collect();
        splits.sort_by_key(|p| !p.ends_with("dpi.apk"));
        for split in splits {
            image = inspect(split, false)?;
            if image.is_some() {
                break;
            }
        }
    }
    task.check()?;
    let presentation = image.unwrap_or(Presentation {
        icon_data_url: None,
        background: None,
    });
    let key = cache::Key::new(catalog, entry);
    let warning = key
        .write(root, &presentation)
        .err()
        .map(|e| format!("缓存保存失败：{e}"));
    Ok(Details {
        presentation,
        warning,
        transferred: transfer.bytes,
        notice: transfer.notice.take(),
    })
}

#[tauri::command]
async fn inspect_app(
    app: AppHandle,
    state: State<'_, Scans>,
    scan_id: u32,
    package_name: String,
) -> Result<Option<Details>, String> {
    let scan = state.get(scan_id)?;
    blocking(move || {
        let root = cache_dir(&app)?;
        struct ReaderSlot<'a>(&'a AtomicUsize);
        impl Drop for ReaderSlot<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::Release);
            }
        }
        let count = scan.readers.fetch_add(1, Ordering::AcqRel);
        let _slot = ReaderSlot(&scan.readers);
        if count >= 2 {
            return Err("正在读取其他应用，请稍后重试。".into());
        }
        let mut transfer = remote::Transfer::default();
        let details = read_details(&scan, &root, &package_name, &mut transfer);
        // 失败、重试和被导出打断的分段也计入本次扫描。
        scan.received.fetch_add(transfer.bytes, Ordering::Relaxed);
        match details {
            Err(reason) if reason == command::PAUSED => Ok(None),
            result => result.map(Some),
        }
    })
    .await
}

#[tauri::command]
fn scan_read_bytes(state: State<'_, Scans>, scan_id: u32) -> Result<u64, String> {
    Ok(state.get(scan_id)?.received.load(Ordering::Relaxed))
}

#[tauri::command]
async fn cache_size(app: AppHandle, clear: bool) -> Result<u64, String> {
    blocking(move || {
        cache::maintain(&cache_dir(&app)?, clear).map_err(|e| format!("缓存维护失败：{e}"))
    })
    .await
}

#[tauri::command]
async fn preview_paths(
    state: State<'_, Scans>,
    scan_id: u32,
    package_name: String,
) -> Result<Preview, String> {
    let scan = state.get(scan_id)?;
    blocking(move || export::preview(scan.catalog()?, &package_name)).await
}

#[tauri::command]
async fn start_export(
    state: State<'_, Scans>,
    scan_id: u32,
    package_name: String,
    options: ExportOptions,
    progress: Channel<Progress>,
) -> Result<ExportResult, String> {
    let scan = state.get(scan_id)?;
    if scan.exporting.swap(true, Ordering::AcqRel) {
        return Err("导出任务正在运行。".into());
    }
    let worker = scan.clone();
    let result = blocking(move || {
        export::export(worker.catalog()?, &package_name, options, &|line| {
            progress
                .send(line)
                .map_err(|e| format!("无法发送导出进度：{e}"))
        })
    })
    .await;
    scan.exporting.store(false, Ordering::Release);
    result
}

pub fn run() {
    tauri::Builder::default()
        .manage(Scans::default())
        .plugin(tauri_plugin_dialog::init())
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::Destroyed = event {
                let state = window.state::<Scans>();
                let guard = state.current.lock().expect("扫描状态异常");
                if let Some(scan) = guard.as_ref() {
                    scan.stopped.store(true, Ordering::Release);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            begin_scan,
            stop_scan,
            list_devices,
            scan_apps,
            cached_apps,
            inspect_app,
            scan_read_bytes,
            cache_size,
            preview_paths,
            start_export
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
