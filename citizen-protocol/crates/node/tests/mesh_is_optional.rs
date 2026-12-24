use std::fs;
use std::path::{Path, PathBuf};

fn collect_manifests(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            if path.file_name().and_then(|name| name.to_str()) == Some("target") {
                continue;
            }
            collect_manifests(&path, out);
        } else if path.file_name().and_then(|name| name.to_str()) == Some("Cargo.toml") {
            out.push(path);
        }
    }
}

fn dependency_name(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
        return None;
    }
    trimmed.split_once('=').map(|(key, _)| key.trim())
}

fn names_mesh(key: &str) -> bool {
    key == "mesh"
        || key == "citizen_mesh"
        || key.starts_with("mesh-")
        || key.starts_with("mesh_")
        || key.starts_with("citizen-mesh")
}

#[test]
fn protocol_manifests_do_not_depend_on_the_mesh() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut manifests = Vec::new();
    collect_manifests(&workspace, &mut manifests);
    assert!(
        !manifests.is_empty(),
        "found no manifests under {}",
        workspace.display()
    );

    let mut offenders = Vec::new();
    for manifest in &manifests {
        let Ok(text) = fs::read_to_string(manifest) else {
            continue;
        };
        for (index, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.starts_with('#') {
                continue;
            }
            let mesh_dependency = dependency_name(line).map(names_mesh).unwrap_or(false);
            let points_into_mesh = trimmed.contains("citizen-mesh") && trimmed.contains("path");
            if mesh_dependency || points_into_mesh {
                offenders.push(format!("{}:{}: {trimmed}", manifest.display(), index + 1));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "the mesh overlay is optional connectivity, not a protocol dependency; \
         citizen-protocol must build and run without citizen-mesh:\n{}",
        offenders.join("\n")
    );
}
