//! Where the baked dog pictures live: `<resource dir>/dog`, beside the executable in a
//! development build and in the installed resource folder in a bundled one. The bundle's
//! resource map copies the bake there at build time; the front end reads `manifest.json` and
//! the frames through the asset protocol (tauri.conf.json's `security.assetProtocol`).

use crate::error::CmdError;
use crate::log::warning;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager};

/// The folder the resource map copies the bake into (`$RESOURCE/dog`).
pub(crate) fn dog_assets_dir(app: &AppHandle) -> Result<PathBuf> {
    let resources = app.path().resource_dir().context("no resource folder for this install")?;
    Ok(dog_assets_dir_from(&resources))
}

/// The join on its own, so the layout is testable without a running app.
pub(crate) fn dog_assets_dir_from(resources: &Path) -> PathBuf {
    resources.join("dog")
}

/// The picture folder as a local filesystem path. The front end passes it through
/// `convertFileSrc`, so the asset protocol and its origin stay a front-end concern.
#[tauri::command]
pub fn dog_assets_base(app: AppHandle) -> Result<String, CmdError> {
    dog_assets_dir(&app).map(|dir| dir.to_string_lossy().into_owned()).map_err(|error| {
        warning!("cannot find the dog picture folder: {error:#}");
        CmdError::new("internal")
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn dog_assets_live_under_the_resource_dog_folder() {
        let dir = super::dog_assets_dir_from(std::path::Path::new("C:/app/resources"));
        assert!(dir.ends_with("dog"));
        assert_eq!(dir, std::path::Path::new("C:/app/resources").join("dog"));
    }
}
