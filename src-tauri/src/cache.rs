use crate::{
    device::{Catalog, InstalledApp},
    presentation::Presentation,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const DAY: u64 = 86400;
const MAX_AGE: u64 = 30 * DAY;
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MAX_RECORD: u64 = 3 * 1024 * 1024;
static WRITE_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Serialize, Deserialize, PartialEq)]
pub struct Key {
    serial: String,
    user: u32,
    package: String,
    path: String,
    version: Option<String>,
    icon_revision: Option<u8>,
}

#[derive(Serialize, Deserialize)]
struct Record {
    key: Key,
    updated_at: u64,
    data: Presentation,
}

fn now() -> io::Result<u64> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(io::Error::other)
}

impl Key {
    pub fn new(catalog: &Catalog, app: &InstalledApp) -> Self {
        Self {
            serial: catalog.serial.clone(),
            user: catalog.user_id,
            package: app.package_name.clone(),
            path: app.base_apk_path.clone(),
            version: app.version_code.clone(),
            icon_revision: Some(2),
        }
    }

    fn file(&self, root: &Path) -> PathBuf {
        // 同设备、用户和包只保留最近一次记录。读取时还要校验完整键。
        let mut hash = DefaultHasher::new();
        (&self.serial, self.user, &self.package).hash(&mut hash);
        root.join(format!("app-{:016x}.json", hash.finish()))
    }

    pub fn read(&self, root: &Path) -> io::Result<Option<Presentation>> {
        let file = match File::open(self.file(root)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        let mut bytes = Vec::new();
        file.take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_RECORD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "缓存记录过大"));
        }
        let record: Record = serde_json::from_slice(&bytes)?;
        let ttl = if self.version.is_some() { MAX_AGE } else { DAY };
        if record.key != *self
            || !now()?
                .checked_sub(record.updated_at)
                .is_some_and(|age| age < ttl)
        {
            return Ok(None);
        }
        let image = |url: &str| {
            url.starts_with("data:image/")
                && url.contains(";base64,")
                && url
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b":/+,;=-".contains(&b))
        };
        let background_valid = record.data.background.as_deref().is_none_or(|value| {
            image(value)
                || (value.len() == 9
                    && value.starts_with('#')
                    && value[1..].bytes().all(|b| b.is_ascii_hexdigit()))
        });
        if record
            .data
            .icon_data_url
            .as_deref()
            .is_some_and(|url| !image(url))
            || !background_valid
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "无效的图标缓存"));
        }
        Ok(Some(record.data))
    }

    pub fn write(&self, root: &Path, data: &Presentation) -> io::Result<()> {
        fs::create_dir_all(root)?;
        let bytes =
            serde_json::to_vec(&serde_json::json!({"key":self, "updated_at":now()?, "data":data}))?;
        if bytes.len() as u64 > MAX_RECORD {
            return Err(io::Error::other("缓存记录超过大小限制"));
        }
        let id = WRITE_ID.fetch_add(1, Ordering::Relaxed);
        let part = root.join(format!("write-{}-{id}.part", std::process::id()));
        let mut output = File::create_new(&part)?;
        let result = output.write_all(&bytes);
        drop(output);
        if let Err(error) = result.and_then(|_| fs::rename(&part, self.file(root))) {
            fs::remove_file(&part)?;
            return Err(error);
        }
        Ok(())
    }
}

// 只遍历应用独立版本目录中的摘要文件，不跟随子目录或链接，不触碰原始 APK 和导出目录。
pub fn maintain(root: &Path, clear: bool) -> io::Result<u64> {
    let dir = match fs::read_dir(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        result => result?,
    };
    let mut entries = Vec::new();
    let mut total = 0;
    for item in dir {
        let item = item?;
        let name = item.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("app-"))
            .and_then(|s| s.strip_suffix(".json"))
        else {
            continue;
        };
        if id.len() != 16
            || !id.bytes().all(|c| c.is_ascii_hexdigit())
            || !item.file_type()?.is_file()
        {
            continue;
        }
        let metadata = item.metadata()?;
        entries.push((metadata.modified()?, item.path(), metadata.len()));
        total += metadata.len();
    }
    entries.sort_unstable();
    let current = SystemTime::now();
    for (modified, path, size) in entries {
        let expired = current
            .duration_since(modified)
            .is_ok_and(|d| d.as_secs() >= MAX_AGE);
        if !clear && total <= MAX_BYTES && !expired {
            break;
        }
        fs::remove_file(path)?;
        total -= size;
    }
    Ok(total)
}
