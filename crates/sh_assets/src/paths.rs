use crate::i18n as lang;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::error::{AssetError, Result};

//项目数据和外部安装分开，模组配置、存档与日志都留在项目目录。
#[derive(Clone)]
pub struct AssetPaths {
    pub root: PathBuf,
    pub game_pack: Option<PathBuf>,
}

//路径文件只负责选择数据源，不参与模组启停配置的读写。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PathConfig {
    game_assets: PathBuf,
}

impl AssetPaths {
    //取出客户端和服务端共用的路径参数，保留原有的项目位置和服务器选项。
    pub fn take_game_assets_arg(args: &mut Vec<String>) -> Result<Option<PathBuf>> {
        let mut path = None;
        let mut i = 0;
        while i < args.len() {
            let value = if args[i] == "--game-assets" {
                args.remove(i);
                if i >= args.len() || args[i].starts_with("--") {
                    return Err(AssetError::Mount(lang::tr("assets.paths.game_assets_requires_installation_directory").into()));
                }
                args.remove(i)
            } else if args[i].starts_with("--game-assets=") {
                args.remove(i)["--game-assets=".len()..].to_owned()
            } else {
                i += 1;
                continue;
            };
            if value.trim().is_empty() || path.is_some() {
                return Err(AssetError::Mount(lang::tr("assets.paths.only_one_non_empty_path").into()));
            }
            path = Some(PathBuf::from(value));
        }
        Ok(path)
    }

    //启动时只解析一次。命令行显式覆盖优先，其次优先本目录自带媒体，
    //避免外部安装或环境变量改变同一份项目的资源内容。
    pub fn resolve(root: PathBuf, cli: Option<PathBuf>) -> Result<Self> {
        if let Some(path) = cli {
            let source = lang::tr("assets.paths.command_line_game_assets");
            let pack = resolve_pack(&path).ok_or_else(|| AssetError::Mount(lang::trf("assets.paths.specified_path_invalid_provides_installation", &[format_args!("{source}"), format_args!("{}", path.display())])))?;
            log::info!("{}", lang::trf("assets.paths.use_specified_read_only_resource", &[format_args!("{source}"), format_args!("{}", pack.display())]));
            return Ok(Self { root, game_pack: Some(pack) });
        }
        if root.join("assets/base/data/rigs").is_dir() {
            log::info!("{}", lang::tr("assets.paths.basic_catalogue_projects_using_machine"));
            return Ok(Self { root, game_pack: None });
        }
        let (source, explicit) = if let Some(path) = std::env::var_os("STONEHEARTH_STEAM_DIR") {
            (lang::tr("assets.paths.environmental_variable_stonehearth_steam_dir"), Some(PathBuf::from(path)))
        } else {
            ("asset_paths.json", configured_path(&root)?)
        };
        let game_pack = if let Some(path) = explicit {
            let pack = resolve_pack(&path).ok_or_else(|| AssetError::Mount(lang::trf("assets.paths.specified_path_invalid_provides_installation", &[format_args!("{source}"), format_args!("{}", path.display())])))?;
            log::info!("{}", lang::trf("assets.paths.use_specified_read_only_resource", &[format_args!("{source}"), format_args!("{}", pack.display())]));
            Some(pack)
        } else {
            let pack = detect_game_pack();
            if let Some(path) = &pack {
                log::info!("{}", lang::trf("assets.paths.automatically_find_read_only_resource", &[format_args!("{}", path.display())]));
            } else {
                return Err(AssetError::Mount(lang::tr("assets.paths.stoneheart_smod_please_configure_game").into()));
            }
            pack
        };
        Ok(Self { root, game_pack })
    }

    //只查找当前安装所属库的可选翻译包，避免与另一个安装混用。
    pub(crate) fn workshop_translation(&self) -> Option<PathBuf> {
        let library = self.game_pack.as_ref()?.parent()?.parent()?.parent()?.parent()?;
        let path = library.join("workshop/content/253250/1359505430/chinese_translation.smod");
        path.is_file().then_some(path)
    }
}

//缺少配置时保留自动发现；明确填写的错误路径不再静默改用其他安装。
fn configured_path(root: &Path) -> Result<Option<PathBuf>> {
    let path = root.join("asset_paths.json");
    let raw = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(AssetError::Io { path, source }),
    };
    let config: PathConfig = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .map_err(|source| AssetError::Json { uri: path.display().to_string(), source })?;
    if config.game_assets.as_os_str().is_empty() {
        return Err(AssetError::Mount(lang::tr("assets.paths.asset_paths_json_s_game").into()));
    }
    Ok(Some(root.join(config.game_assets)))
}

//目录入口只寻找主资源包，不扫描或启用安装目录中的调试模组。
fn resolve_pack(path: &Path) -> Option<PathBuf> {
    if path.is_file() && path.extension().is_some_and(|s| s.eq_ignore_ascii_case("smod")) {
        return Some(path.to_path_buf());
    }
    if !path.is_dir() { return None; }
    ["mods/stonehearth.smod", "stonehearth.smod"].into_iter()
        .map(|rel| path.join(rel)).find(|p| p.is_file())
}

//沿用未配置时的常见 Steam 库位置。
fn detect_game_pack() -> Option<PathBuf> {
    [
        r"E:\steam", r"D:\steam", r"C:\Program Files (x86)\Steam",
        r"D:\SteamLibrary", r"E:\SteamLibrary",
    ].into_iter().map(|dir| Path::new(dir).join("steamapps/common/Stonehearth/mods/stonehearth.smod"))
        .find(|p| p.is_file())
}
