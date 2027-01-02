use asc_arsc::{EntryValue, ResTable, TYPE_STRING};
use asc_axml::{Attribute, Element};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    io::{Read, Seek},
    path::Path,
};
use zip::ZipArchive;

const MAX_ICON: u64 = 1024 * 1024;
const MAX_TABLE: u64 = 64 * 1024 * 1024;
const MAX_MANIFEST: u64 = 8 * 1024 * 1024;

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Presentation {
    pub icon_data_url: Option<String>,
    pub background: Option<String>,
}

#[derive(Default)]
pub struct Icons {
    roots: Vec<u32>,
    foreground: Option<u32>,
    background: Option<String>,
    missing_files: Vec<String>,
}

fn image_mime(path: &str) -> Option<&'static str> {
    let (_, ext) = path.rsplit_once('.')?;
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "gif" => Some("image/gif"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

fn resource<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    limit: u64,
) -> Result<Vec<u8>, String> {
    let file = archive
        .by_name(name)
        .map_err(|e| format!("无法定位 {name}：{e}"))?;
    let expected = file.size();
    if expected == 0 || expected > limit {
        return Err(format!("{name} 的资源大小无效或超过限制"));
    }
    let mut data = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut data)
        .map_err(|e| format!("读取 {name} 失败：{e}"))?;
    if data.len() as u64 != expected {
        return Err(format!("{name} 的资源长度不符"));
    }
    Ok(data)
}

fn bitmap<R: Read + Seek>(zip: &mut ZipArchive<R>, path: &str) -> Result<String, String> {
    let mime = image_mime(path).ok_or("不支持的图标类型")?;
    let bytes = resource(zip, path, MAX_ICON)?;
    Ok(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

fn standard_icon<R: Read + Seek>(zip: &ZipArchive<R>) -> Option<String> {
    // 仅以明确的启动图标名快速匹配，排除通知、广告、图层和普通按钮图标。
    zip.file_names_raw()
        .filter_map(|raw| std::str::from_utf8(raw).ok())
        .filter_map(|path| {
            let dir = path.strip_prefix("res/")?.split_once('/')?.0;
            if !matches!(dir.split('-').next(), Some("mipmap" | "drawable"))
                || image_mime(path).is_none()
            {
                return None;
            }
            let stem = Path::new(path).file_stem()?.to_str()?;
            let priority = match stem {
                "ic_launcher" | "app_icon" | "ic_launcher_android" => 3,
                "ic_launcher_round" | "app_icon_round" | "ic_app_launcher" => 2,
                "icon" | "launcher" | "ic_app_icon" if dir.starts_with("mipmap") => 1,
                _ => return None,
            };
            let dpi = ["ldpi", "mdpi", "hdpi", "xhdpi", "xxhdpi", "xxxhdpi"]
                .iter()
                .position(|density| dir.split('-').any(|token| token == *density));
            Some(((priority, dir.starts_with("mipmap"), dpi), path))
        })
        .max_by_key(|(score, _)| *score)
        .map(|(_, name)| name.to_owned())
}

fn parse_xml<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    limit: u64,
) -> Result<Element, String> {
    let bytes = resource(archive, name, limit)?;
    asc_axml::parse_tree(&bytes, None).map_err(|e| format!("解析 {name} 失败：{e}"))
}

fn icon_ids(manifest: &Element, package: &str) -> Result<Vec<u32>, String> {
    if manifest.name != "manifest"
        || manifest.plain("package").map(|attr| attr.value.as_str()) != Some(package)
    {
        return Err("基础 APK 的包名与扫描结果不符，请重新扫描。".into());
    }
    let app = manifest
        .children_named("application")
        .next()
        .ok_or("基础 APK 缺少 application 节点")?;
    let launchers = app.children.iter().filter(|child| {
        matches!(child.name.as_str(), "activity" | "activity-alias")
            && child.children_named("intent-filter").any(|filter| {
                filter.children_named("category").any(|category| {
                    category
                        .android("name")
                        .is_some_and(|a| a.value == "android.intent.category.LAUNCHER")
                })
            })
    });
    let mut ids = Vec::new();
    for node in launchers.chain(std::iter::once(app)) {
        for name in ["icon", "roundIcon"] {
            if let Some(id) = node.android(name).and_then(Attribute::reference) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }
    Ok(ids)
}

// 跟随资源别名，保留同一 ID 的各密度版本。分包中的资源 ID 沿用基础包的清单。
fn resource_files(table: &ResTable, id: u32) -> Result<Vec<String>, String> {
    let mut stack = vec![id];
    let mut visited = HashSet::new();
    let mut candidates = Vec::new();
    while let Some(next) = stack.pop() {
        if !visited.insert(next) {
            continue;
        }
        if visited.len() > 64 {
            return Err("图标资源引用超出限制".into());
        }
        for item in table.values(next) {
            if let EntryValue::Simple(value) = item.value {
                if value.is_reference() {
                    stack.push(value.data);
                } else if value.kind == TYPE_STRING {
                    if let Some(path) = table.string(value.data) {
                        let bitmap = image_mime(&path).is_some();
                        if bitmap || path.ends_with(".xml") {
                            candidates.push((bitmap, item.config.density, path.into_owned()));
                        }
                    }
                }
            }
        }
    }
    candidates.sort_unstable_by(|a, b| b.cmp(a));
    Ok(candidates.into_iter().map(|(_, _, path)| path).collect())
}

fn color(attr: &Attribute, table: &ResTable) -> Option<String> {
    let (kind, data) = if let Some(id) = attr.reference() {
        let entry = table.resolve_default(id).ok()?;
        let EntryValue::Simple(v) = entry.value else {
            return None;
        };
        (v.kind, v.data)
    } else {
        (attr.kind, attr.data)
    };
    if !(asc_axml::TYPE_INT_COLOR_ARGB8..=asc_axml::TYPE_INT_COLOR_RGB4).contains(&kind) {
        return None;
    }
    Some(format!("#{:08x}", data.rotate_left(8)))
}

fn number(node: &Element, name: &str) -> Option<f32> {
    let attr = node.android(name)?;
    let value = match attr.kind {
        asc_axml::TYPE_FLOAT => f32::from_bits(attr.data),
        _ => attr.as_int()? as f32,
    };
    value.is_finite().then_some(value)
}

fn vector(node: &Element, table: &ResTable) -> Option<String> {
    let width = number(node, "viewportWidth")?;
    let height = number(node, "viewportHeight")?;
    if width <= 0.0 || height <= 0.0 {
        return None;
    }
    let mut svg =
        format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {width} {height}">"#);
    let mut drawn = false;
    for path in &node.children {
        if path.name != "path" {
            return None;
        }
        let d = &path.android("pathData")?.value;
        // 只输出路径语法中的字符，XML 中的其他内容不进入 WebView。
        if d.is_empty()
            || !d
                .bytes()
                .all(|b| b.is_ascii_digit() || b" \t\r\n.,+-eEMmLlHhVvCcSsQqTtAaZz".contains(&b))
        {
            return None;
        }
        let fill = color(path.android("fillColor")?, table)?;
        let opacity = number(path, "fillAlpha").unwrap_or(1.0).clamp(0.0, 1.0);
        svg.push_str(&format!(
            r#"<path fill="{fill}" fill-opacity="{opacity}" d="{d}"/>"#
        ));
        if svg.len() as u64 > MAX_ICON {
            return None;
        }
        drawn = true;
    }
    svg.push_str("</svg>");
    drawn.then(|| format!("data:image/svg+xml;base64,{}", STANDARD.encode(svg)))
}

fn drawable<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    table: &ResTable,
    id: u32,
    depth: usize,
) -> Result<Option<String>, String> {
    if depth > 6 {
        return Err("图标图层引用过深".into());
    }
    for name in resource_files(table, id)? {
        if zip.index_for_name(&name).is_none() {
            continue;
        }
        if image_mime(&name).is_some() {
            return bitmap(zip, &name).map(Some);
        }
        let node = parse_xml(zip, &name, MAX_ICON)?;
        if node.name == "vector" {
            return Ok(vector(&node, table));
        }
        if matches!(node.name.as_str(), "bitmap" | "inset") {
            if let Some(reference) = node
                .android("src")
                .or_else(|| node.android("drawable"))
                .and_then(Attribute::reference)
            {
                return drawable(zip, table, reference, depth + 1);
            }
        }
    }
    Ok(None)
}

impl Icons {
    pub fn inspect<R: Read + Seek>(
        &mut self,
        reader: R,
        package: &str,
        base: bool,
    ) -> Result<Option<Presentation>, String> {
        let mut zip = ZipArchive::new(reader).map_err(|e| format!("打开 APK 失败：{e}"))?;
        if let Some(name) = standard_icon(&zip) {
            return Ok(Some(Presentation {
                icon_data_url: Some(bitmap(&mut zip, &name)?),
                background: None,
            }));
        }
        if base {
            let manifest = parse_xml(&mut zip, "AndroidManifest.xml", MAX_MANIFEST)?;
            self.roots = icon_ids(&manifest, package)?;
        }
        for path in &self.missing_files {
            if zip.index_for_name(path).is_some() {
                return Ok(Some(Presentation {
                    icon_data_url: Some(bitmap(&mut zip, path)?),
                    background: None,
                }));
            }
        }
        if self.roots.is_empty() || zip.index_for_name("resources.arsc").is_none() {
            return Ok(None);
        }
        let table = ResTable::parse(resource(&mut zip, "resources.arsc", MAX_TABLE)?)
            .map_err(|e| format!("解析图标资源表失败：{e}"))?;
        if let Some(id) = self.foreground {
            if let Some(image) = drawable(&mut zip, &table, id, 0)? {
                return Ok(Some(Presentation {
                    icon_data_url: Some(image),
                    background: self.background.take(),
                }));
            }
        }
        for &id in &self.roots {
            for path in resource_files(&table, id)? {
                if zip.index_for_name(&path).is_none() {
                    if image_mime(&path).is_some() {
                        self.missing_files.push(path);
                    }
                    continue;
                }
                if image_mime(&path).is_some() {
                    return Ok(Some(Presentation {
                        icon_data_url: Some(bitmap(&mut zip, &path)?),
                        background: None,
                    }));
                }
                let node = parse_xml(&mut zip, &path, MAX_ICON)?;
                let image = match node.name.as_str() {
                    "vector" => vector(&node, &table),
                    "adaptive-icon" => {
                        let layer = |name| {
                            node.children_named(name)
                                .next()
                                .and_then(|n| n.android("drawable"))
                        };
                        let Some(fg) = layer("foreground").and_then(Attribute::reference) else {
                            continue;
                        };
                        self.foreground = Some(fg);
                        if let Some(bg) = layer("background") {
                            self.background = color(bg, &table);
                            if self.background.is_none() {
                                if let Some(id) = bg.reference() {
                                    self.background = drawable(&mut zip, &table, id, 0)?;
                                }
                            }
                        }
                        drawable(&mut zip, &table, fg, 0)?
                    }
                    "inset" | "bitmap" => drawable(&mut zip, &table, id, 0)?,
                    _ => None,
                };
                if image.is_some() {
                    return Ok(Some(Presentation {
                        icon_data_url: image,
                        background: self.background.take(),
                    }));
                }
            }
        }
        Ok(None)
    }
}
