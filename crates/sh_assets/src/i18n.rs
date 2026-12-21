use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::{OnceLock, RwLock};

use serde_json::Value;

use crate::error::{AssetError, Result};
use crate::manifest::ModRegistry;
use crate::paths::AssetPaths;
use crate::vfs::{ModVfs, MountedPack};

mod text;
mod mod_info;
pub use mod_info::refresh_mod_info;
pub use text::{ExpectText, label, resolve_text, tr, trf};
pub use sh_mod_api::message;

// 单个已发现的语言元数据（供设置界面语言下拉选择使用）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocaleInfo {
    pub code: String,
    pub display_name: String,
    pub entry_count: usize,
}

// 统一多语言词典仓库（支持核心资产 + 外部 Mod/.smod + 用户 locales/ 三层覆盖与热切换）
struct I18nStore {
    active_code: String,
    english_backup: bool,
    locales: BTreeMap<String, LocaleBundle>,
}

#[derive(Default)]
struct LocaleBundle {
    display_name: String,
    entries: HashMap<String, Entry>,
}

//只在固定标签需要跨帧借用时缓存静态引用。
struct Entry {
    value: String,
    label: OnceLock<&'static str>,
}

static GLOBAL_I18N: OnceLock<RwLock<I18nStore>> = OnceLock::new();

//所有界面共用当前语言和词典。
fn store() -> &'static RwLock<I18nStore> {
    GLOBAL_I18N.get_or_init(|| {
        RwLock::new(I18nStore {
            active_code: "zh-CN".to_string(),
            english_backup: true,
            locales: BTreeMap::new(),
        })
    })
}

//资源构建时名称已按词典解析。如果随后加载失败，旧界面还需要原词典。
pub struct LocaleUpdate(Option<I18nStore>);

impl LocaleUpdate {
    //仅在资源和模组都准备好后释放旧词典。
    pub fn commit(mut self) { self.0 = None; }
}

impl Drop for LocaleUpdate {
    //热更新失败时还原词条和语言选择，不再重新读取磁盘。
    fn drop(&mut self) {
        if let Some(previous) = self.0.take() {
            *store().write().unwrap() = previous;
        }
    }
}

//首次挂载前先让启动画面、命令行和加载错误使用已选语言。
pub fn bootstrap(root: &Path, code: &str) {
    let mut locales = BTreeMap::new();
    load_locales_from_dir(&root.join("assets/base/locales"), None, &mut locales);
    load_locales_from_dir(&root.join("locales"), None, &mut locales);
    *store().write().unwrap() = I18nStore { active_code: code.to_owned(), english_backup: true, locales };
}

//只读取生效的资源包并应用 overrides/mixintos，项目语言与用户词典保留独立覆盖顺序。
pub(crate) fn prepare(
    paths: &AssetPaths,
    vfs: &ModVfs,
    registry: &ModRegistry,
    discovered: &[crate::mod_manager::DiscoveredMod],
    active_code: &str,
) -> Result<LocaleUpdate> {
    let mut locales = BTreeMap::new();
    for pack in vfs.mounted_packs().iter().filter(|p| p.namespace == "stonehearth" && p.is_smod) {
        load_archive_locales(pack, vfs, registry, &mut locales)?;
    }
    if let Some(path) = paths.workshop_translation() {
        load_workshop_chinese_pack(&path, &mut locales)?;
    }
    load_locales_from_dir(&paths.root.join("assets/base/locales"), None, &mut locales);
    for pack in vfs.mounted_packs().iter().filter(|p| p.namespace != "stonehearth") {
        if pack.is_smod {
            load_archive_locales(pack, vfs, registry, &mut locales)?;
        } else {
            load_locales_from_dir(&pack.source_path.join("locales"), Some(&pack.namespace), &mut locales);
        }
    }
    mod_info::merge(mod_info::read(discovered, vfs), &mut locales);
    load_locales_from_dir(&paths.root.join("locales"), None, &mut locales);

    let chosen = if locales.contains_key(active_code) {
        active_code.to_string()
    } else if locales.contains_key("zh-CN") {
        "zh-CN".to_string()
    } else if locales.contains_key("en") {
        "en".to_string()
    } else {
        locales.keys().next().cloned().unwrap_or_else(|| "zh-CN".to_string())
    };

    let next = I18nStore { active_code: chosen, english_backup: store().read().unwrap().english_backup, locales };
    let previous = std::mem::replace(&mut *store().write().unwrap(), next);
    Ok(LocaleUpdate(Some(previous)))
}

//控制未翻译词条是否继续查找英文词典。
pub fn set_english_backup(enabled: bool) {
    store().write().unwrap().english_backup = enabled;
}

//切换到已经加载的语言。
pub fn set_language(code: &str) -> bool {
    let mut guard = store().write().unwrap();
    if !guard.locales.contains_key(code) { return false; }
    code.clone_into(&mut guard.active_code);
    true
}

//读取用户当前选定的语言代码。
pub fn current_language() -> String {
    store().read().unwrap().active_code.clone()
}

//列出内置词典、模组和用户提供的语言。
pub fn available_languages() -> Vec<LocaleInfo> {
    let guard = store().read().unwrap();
    guard
        .locales
        .iter()
        .map(|(code, b)| LocaleInfo {
            code: code.clone(),
            display_name: if b.display_name.is_empty() {
                code.clone()
            } else {
                b.display_name.clone()
            },
            entry_count: b.entries.len(),
        })
        .collect()
}

impl I18nStore {
    //界面标签和格式化消息使用同一查询顺序。
    fn entry(&self, key: &str) -> Option<&Entry> {
        self.find(key, true)
    }

    //部分模组的野生动物名称直接引用另一条词典记录。仅跟随完整引用，限制循环别名。
    fn find(&self, key: &str, include_chinese: bool) -> Option<&Entry> {
        let get = |key: &str| {
            let lookup = |code: &str| self.locales.get(code)?.entries.get(key);
            lookup(&self.active_code)
                .or_else(|| if self.english_backup && self.active_code != "en" { lookup("en") } else { None })
                .or_else(|| if include_chinese { lookup("zh-CN") } else { None })
        };
        //本体资源定义使用 i18n(stonehearth:...)，而基础词典按无命名空间的裸键保存。
        let resolve = |key: &str| get(key).or_else(|| key.strip_prefix("stonehearth.").and_then(get));
        let mut entry = resolve(key)?;
        for _ in 0..12 {
            let Some(alias) = entry.value.strip_prefix("i18n(").and_then(|v| v.strip_suffix(')')) else { break };
            if alias.contains(['(', ')', '|']) { break; }
            entry = resolve(&alias.replace(':', "."))?;
        }
        Some(entry)
    }
}

//没有默认文本时，英文缺词后再查简体中文。
pub fn t(key: &str) -> String {
    store().read().unwrap().entry(key).map_or_else(|| key.to_owned(), |e| e.value.clone())
}

//调用方提供的文本优先于缺失的翻译键。
pub fn t_or(key: &str, fallback: &str) -> String {
    let guard = store().read().unwrap();
    guard.find(key, false).map_or(fallback, |e| &e.value).to_owned()
}

// 带命名占位符 {key} 替换的格式化翻译
pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    let mut s = t(key);
    for &(k, v) in args {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    s
}

//仅查询当前语言，便于建筑列表在英文文本之前使用本地名称。
pub(crate) fn active_translation(raw: &str) -> Option<String> {
    let key = raw.strip_prefix("i18n(")?.strip_suffix(')')?.replace(':', ".");
    let guard = store().read().unwrap();
    guard.locales.get(&guard.active_code)?.entries.get(&key).map(|e| e.value.clone())
}

//目录词典按文件名合并，未安装用户语言包时目录可以不存在。
fn load_locales_from_dir(dir: &Path, ns: Option<&str>, out: &mut BTreeMap<String, LocaleBundle>) {
    read_locale_files(dir, |stem, text, path| merge_locale_json(stem, ns, text, out, path));
}

//按固定顺序读取 UTF-8 词典，清单预览和正式挂载共用文件检查。
fn read_locale_files(dir: &Path, mut read: impl FnMut(&str, &str, &Path)) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
        Err(e) => { log::warn!("{}", trf("assets.i18n.unable_list_dictionary_directories", &[format_args!("{}", dir.display()), format_args!("{e}")])); return; }
    };
    let mut files = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "json") { files.push(path); }
            }
            Err(e) => log::warn!("{}", trf("assets.i18n.unable_read_dictionary_directory_entry", &[format_args!("{}", dir.display()), format_args!("{e}")])),
        }
    }
    files.sort_unstable();
    for path in files {
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
        match fs::read_to_string(&path) {
            Ok(text) => read(stem, &text, &path),
            Err(e) => log::warn!("{}", trf("assets.i18n.unable_read_dictionary", &[format_args!("{}", path.display()), format_args!("{e}")])),
        }
    }
}

//走统一 ModRegistry 管线加载归档内语言包，自动应用 overrides 与 mixintos。
fn load_archive_locales(
    pack: &MountedPack,
    vfs: &ModVfs,
    registry: &ModRegistry,
    out: &mut BTreeMap<String, LocaleBundle>,
) -> Result<()> {
    for file in pack.locale_files() {
        let vfs_path = format!("{}/locales/{file}", pack.namespace);
        let stem = Path::new(&file).file_stem().and_then(|s| s.to_str()).unwrap();
        let val = registry.load_merged_json(vfs, &vfs_path)?;
        merge_locale_value(stem, Some(&pack.namespace), &val, out);
    }
    Ok(())
}

//创意工坊汉化包还附有旧译文、英文底稿和配方补丁，只合并各命名空间的正式简体中文词典。
fn load_workshop_chinese_pack(path: &Path, out: &mut BTreeMap<String, LocaleBundle>) -> Result<()> {
    let io = |source| AssetError::Io { path: path.to_path_buf(), source };
    let zip_error = |source| AssetError::Zip { archive: path.to_path_buf(), source };
    let file = fs::File::open(path).map_err(io)?;
    let mut zip = zip::ZipArchive::new(file).map_err(zip_error)?;
    for i in 0..zip.len() {
        let name = zip.name_for_index(i).unwrap().map_err(zip_error)?.replace('\\', "/");
        let Some(rel) = name.strip_prefix("chinese_translation/translations/") else { continue; };
        let Some((ns, file)) = rel.strip_prefix("mods/").unwrap_or(rel).split_once('/') else { continue; };
        if file != "zh-CN.json" { continue; }
        let mut text = String::new();
        zip.by_index(i).map_err(zip_error)?.read_to_string(&mut text).map_err(io)?;
        merge_locale_json("zh-CN", Some(&ns.to_ascii_lowercase()), &text, out, Path::new(&name));
    }
    Ok(())
}

//独立词典损坏时报告具体文件，其他可用语言仍能加载。
fn merge_locale_json(
    file_stem: &str,
    ns: Option<&str>,
    json_text: &str,
    out: &mut BTreeMap<String, LocaleBundle>,
    path: &Path,
) {
    let trimmed = json_text.trim_start_matches('\u{feff}');
    match serde_json::from_str::<Value>(trimmed) {
        Ok(val) => merge_locale_value(file_stem, ns, &val, out),
        Err(e) => log::warn!("{}", trf("assets.i18n.dictionary_format_error", &[format_args!("{}", path.display()), format_args!("{e}")])),
    }
}

//按命名空间写入词条，项目和用户词典可直接使用完整键名。
fn merge_locale_value(
    file_stem: &str,
    ns: Option<&str>,
    val: &Value,
    out: &mut BTreeMap<String, LocaleBundle>,
) {
    let Some(obj) = val.as_object() else {
        return;
    };
    let code = obj
        .get("_meta")
        .and_then(|m| m.get("code"))
        .and_then(|v| v.as_str())
        .unwrap_or(file_stem)
        .to_string();
    let display_name = obj
        .get("_meta")
        .and_then(|m| m.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let bundle = out.entry(code).or_default();
    if !display_name.is_empty() {
        bundle.display_name = display_name;
    }
    let write_bare = ns.is_none() || ns == Some("stonehearth");
    for (k, v) in obj {
        if k == "_meta" {
            continue;
        }
        if let Some(ns_name) = ns {
            let prefixed = format!("{ns_name}.{k}");
            flatten_json_entries(&prefixed, v, &mut bundle.entries);
        }
        if write_bare {
            flatten_json_entries(k, v, &mut bundle.entries);
        }
    }
}

//把嵌套的 JSON 对象展开为可直接查找的点分键。
fn flatten_json_entries(prefix: &str, val: &Value, map: &mut HashMap<String, Entry>) {
    match val {
        Value::String(s) => {
            map.insert(prefix.to_string(), Entry { value: label_text(s), label: OnceLock::new() });
        }
        Value::Object(obj) => {
            for (k, v) in obj {
                let next = format!("{prefix}.{k}");
                flatten_json_entries(&next, v, map);
            }
        }
        Value::Array(items) => {
            for (index, value) in items.iter().enumerate() {
                flatten_json_entries(&format!("{prefix}.{index}"), value, map);
            }
        }
        _ => {}
    }
}

//将词条中的网页排版转换成游戏标签能直接显示的文字，保留字面比较符。
fn label_text(value: &str) -> String {
    if !value.contains('<') { return value.to_owned(); }
    let mut text = String::with_capacity(value.len());
    let mut rest = value;
    while let Some((before, after)) = rest.split_once('<') {
        text.push_str(before);
        let Some((tag, tail)) = after.split_once('>') else {
            text.push('<');
            text.push_str(after);
            return text;
        };
        let name = tag.trim_start_matches('/').split([' ', '/', '\t', '\n']).next().unwrap_or("");
        match name {
            "br" => text.push('\n'),
            "p" | "div" | "li" | "ul" => {
                if !text.is_empty() && !text.ends_with('\n') { text.push('\n'); }
                if name == "li" && !tag.starts_with('/') { text.push_str("• "); }
            }
            "font" | "i" | "b" | "strong" | "span" | "em" => {}
            _ => { text.push('<'); rest = after; continue; }
        }
        rest = tail;
    }
    text.push_str(rest);
    text.truncate(text.trim_end_matches('\n').len());
    text
}
