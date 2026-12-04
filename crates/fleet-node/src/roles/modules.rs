//! The role files enabled modules ship (ADR 0186): `roles = [...]` in a
//! `module.toml`. A module's folder is read once, hashed against the
//! record the user approved, and its roles are parsed from those bytes.

use std::path::{Path, PathBuf};

use fleet_module::package::{LOCAL_NODE, install};

use super::{
    FakeFs, Listing, MAX_DIR_ENTRIES, MAX_FILE_BYTES, Role, RoleFs, Source, Spec, load_file,
};
use crate::store::ModuleRecord;

/// One enabled module's roles.
#[derive(Clone, Debug)]
pub struct ModuleRoles {
    pub module: String,
    /// Its installed folder, `<state_dir>/modules/<module>`.
    pub dir: PathBuf,
    /// What was read of it, or why it cannot be loaded.
    pub files: Result<ModuleFiles, String>,
}

/// A module's folder as it was hashed.
#[derive(Clone, Debug)]
pub struct ModuleFiles {
    /// The manifest's `roles`: files in the folder.
    pub roles: Vec<String>,
    /// The folder's files, at their paths under [`ModuleRoles::dir`].
    pub fs: FakeFs,
}

/// The roles of the enabled modules among `records`, each loaded from
/// `<state_dir>/modules/<name>/` if it still has the approved hash. A
/// disabled module is not read at all.
pub fn installed_modules(state_dir: &Path, records: &[ModuleRecord]) -> Vec<ModuleRoles> {
    let modules = install::modules_dir(state_dir);
    records
        .iter()
        .filter(|r| r.enabled)
        .map(|r| {
            let dir = modules.join(&r.name);
            let files =
                install::read_installed(&modules, &r.name, &r.hash, &[LOCAL_NODE], MAX_FILE_BYTES)
                    .map(|(package, files)| ModuleFiles {
                        roles: package.roles,
                        fs: files.into_iter().fold(FakeFs::new(), |fs, (rel, bytes)| {
                            fs.file(dir.join(rel), bytes)
                        }),
                    });
            ModuleRoles {
                module: r.name.clone(),
                dir,
                files,
            }
        })
        .collect()
}

/// Adds every module's roles to `out`. `false` when some module's roles
/// are unknown.
pub(super) fn read(modules: Result<&[ModuleRoles], &str>, out: &mut Listing) -> bool {
    let modules = match modules {
        Ok(m) => m,
        Err(e) => {
            out.errors.push(e.to_owned());
            return false;
        }
    };
    let mut all = true;
    for m in modules {
        match &m.files {
            Ok(files) if files.roles.len() <= MAX_DIR_ENTRIES => {
                for file in &files.roles {
                    out.roles.push(load(m, &files.fs, file));
                }
            }
            Ok(_) => {
                out.errors.push(format!(
                    "module {}: more than {MAX_DIR_ENTRIES} roles; its roles are skipped",
                    m.module
                ));
                all = false;
            }
            Err(e) => {
                out.errors.push(e.clone());
                all = false;
            }
        }
    }
    all
}

/// Module `m`'s role file `file` (the manifest checked that it stays in
/// the folder). The role is named by the file's stem.
fn load(m: &ModuleRoles, fs: &dyn RoleFs, file: &str) -> Role {
    // Without the `./` a manifest may write.
    let rel: PathBuf = Path::new(file).components().collect();
    let rel = rel.strip_prefix(".").unwrap_or(&rel);
    let path = m.dir.join(rel);
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut role = match (file_name.strip_suffix(".toml"), path.parent()) {
        (Some(name), Some(dir)) => load_file(fs, dir, &m.dir, name, Source::Module),
        _ => Role {
            name: file_name.clone(),
            source: Source::Module,
            module: None,
            path: Some(path.clone()),
            spec: Spec {
                title: file_name,
                ..Spec::default()
            },
            instructions: None,
            error: Some("a role file's name must end in .toml".into()),
            shadowed_by: None,
        },
    };
    role.module = Some(m.module.clone());
    role
}
