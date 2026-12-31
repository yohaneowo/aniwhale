//! `src-tauri/mpv-config` inside the program, for an app that does not ship
//! the folder beside itself (AniWhale's installer does).

use std::io::Result;
use std::path::Path;

macro_rules! files {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_bytes!(concat!("../../../src-tauri/mpv-config/", $name)))),*]
    };
}

const FILES: &[(&str, &[u8])] = files![
    "mpv.conf",
    "input.conf",
    "scripts/aniwhale.lua",
    "shaders/anime4k/Anime4K_AutoDownscalePre_x2.glsl",
    "shaders/anime4k/Anime4K_AutoDownscalePre_x4.glsl",
    "shaders/anime4k/Anime4K_Clamp_Highlights.glsl",
    "shaders/anime4k/Anime4K_Restore_CNN_M.glsl",
    "shaders/anime4k/Anime4K_Restore_CNN_VL.glsl",
    "shaders/anime4k/Anime4K_Upscale_CNN_x2_M.glsl",
    "shaders/anime4k/Anime4K_Upscale_CNN_x2_S.glsl",
    "shaders/anime4k/Anime4K_Upscale_CNN_x2_VL.glsl",
    "shaders/anime4k/LICENSE",
];

/// Make `dir` the folder for [`crate::player::PlayRequest::config_dir`]. A
/// file that already says the same is left alone. mpv runs every script in
/// `scripts`, so `dir` must be the app's own.
pub fn write(dir: &Path) -> Result<()> {
    for (name, bytes) in FILES {
        let path = dir.join(name);
        if std::fs::read(&path).is_ok_and(|b| b == *bytes) {
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, bytes)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let name = format!("{prefix}{}", e.file_name().to_string_lossy());
            if e.path().is_dir() {
                names(&e.path(), &format!("{name}/"), out);
            } else {
                out.push(name);
            }
        }
    }

    /// A shader or script added to the folder must be added to the list too.
    #[test]
    fn every_file_of_the_folder_is_written() {
        let mut source = vec![];
        names(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src-tauri/mpv-config"), "", &mut source);
        source.retain(|n| n != "README.md");
        source.sort();
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("scripts")).unwrap();
        std::fs::write(tmp.path().join("scripts/aniwhale.lua"), "an older one").unwrap();
        write(tmp.path()).unwrap();
        let mut written = vec![];
        names(tmp.path(), "", &mut written);
        written.sort();
        assert_eq!(written, source);
        assert_eq!(std::fs::read(tmp.path().join("scripts/aniwhale.lua")).unwrap(), include_bytes!("../../../src-tauri/mpv-config/scripts/aniwhale.lua"));
    }
}
