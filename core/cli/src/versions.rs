//! Compiled-in contract versions and the bootstrap manifest (`core/release.toml`).

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::error::{ErrorCode, KbError, Result};
use crate::launcher::fingerprint::{has_sources, is_partial};

pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const MANIFEST_VERSION: u32 = 1;
pub const DOCUMENT_SCHEMA: u32 = 2;
pub const OLDEST_READABLE_DOCUMENT_SCHEMA: u32 = 1;
pub const PROTOCOL: u32 = 1;
pub const PROTOCOL_ID: &str = "kb.cli.v1";
pub const INDEX_SCHEMA: u32 = 2;
pub const SKILL_PROTOCOL: u32 = 3;
/// Bumped whenever parsing output for identical bytes changes (invalidates parse caches).
pub const PARSER_VERSION: u32 = 6;

pub fn supports_document_schema(version: u32) -> bool {
    (OLDEST_READABLE_DOCUMENT_SCHEMA..=DOCUMENT_SCHEMA).contains(&version)
}

/// Engine fingerprint of the sources this binary was built from, computed by `build.rs`
/// (`launcher::fingerprint`), or "unknown" for a build outside a full checkout. `kb` runs a
/// binary as the engine of a checkout only when it reports that checkout's fingerprint.
pub const BUILD_FINGERPRINT: &str = env!("KB_BUILD_FINGERPRINT");

/// Path of the manifest relative to the KB root.
pub const MANIFEST_PATH: &str = "core/release.toml";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReleaseManifest {
    /// Bootstrap manifest version (must be 1).
    #[schemars(extend("const" = 1))]
    pub manifest: u32,
    pub engine_version: String,
    pub document_schema: u32,
    pub protocol: u32,
    pub index_schema: u32,
    pub skill_protocol: u32,
    #[serde(default)]
    pub migrates_from: Vec<u32>,
    pub rust_toolchain: String,
    pub min_git: String,
    pub engine_paths: Vec<String>,
    pub project_paths: Vec<String>,
}

impl ReleaseManifest {
    pub fn parse(text: &str) -> Result<Self> {
        let m: ReleaseManifest = toml::from_str(text).map_err(|e| {
            KbError::new(
                ErrorCode::RuntimeIncompatible,
                format!("cannot parse {MANIFEST_PATH}: {e}"),
            )
        })?;
        if m.manifest != MANIFEST_VERSION {
            return Err(KbError::new(
                ErrorCode::RuntimeIncompatible,
                format!(
                    "unsupported bootstrap manifest version {} (this engine understands {})",
                    m.manifest, MANIFEST_VERSION
                ),
            ));
        }
        Ok(m)
    }

    /// The manifest this binary was built for.
    pub fn compiled() -> CompiledVersions {
        CompiledVersions::current()
    }

    /// Differences between this manifest and the running engine, as (field, manifest, runtime).
    pub fn mismatches(&self, rt: &CompiledVersions) -> Vec<(String, String, String)> {
        let mut out = Vec::new();
        let mut cmp = |field: &str, a: String, b: String| {
            if a != b {
                out.push((field.to_string(), a, b));
            }
        };
        cmp(
            "engine_version",
            self.engine_version.clone(),
            rt.engine_version.to_string(),
        );
        cmp(
            "document_schema",
            self.document_schema.to_string(),
            rt.document_schema.to_string(),
        );
        cmp(
            "protocol",
            self.protocol.to_string(),
            rt.protocol.to_string(),
        );
        cmp(
            "index_schema",
            self.index_schema.to_string(),
            rt.index_schema.to_string(),
        );
        cmp(
            "skill_protocol",
            self.skill_protocol.to_string(),
            rt.skill_protocol.to_string(),
        );
        out
    }

    /// The [`mismatches`](Self::mismatches) that keep the running engine from serving the KB
    /// checkout at `root`. A checkout without engine sources has no engine of its own to
    /// differ from: only the contract versions count, not the engine version.
    pub fn incompatibilities(&self, root: &Path) -> Vec<(String, String, String)> {
        let mut mm = self.mismatches(&CompiledVersions::current());
        if mm.iter().any(|(f, _, _)| f == "engine_version") && !has_sources(root) {
            mm.retain(|(f, _, _)| f != "engine_version");
        }
        mm
    }
}

/// How to repair a KB checkout that holds only part of the engine sources: no runtime can be
/// built for it.
pub const PARTIAL_SOURCES_HINT: &str = "this KB checkout holds only part of the engine sources: restore them from the upstream revision, or remove them all (core/cli, core/providers, Cargo.toml, Cargo.lock, rust-toolchain.toml) and let the installed kb serve it";

/// How to get the KB checkout at `root` served by a fitting engine (`RUNTIME_INCOMPATIBLE`).
pub fn runtime_hint(root: &Path) -> &'static str {
    if is_partial(root) {
        PARTIAL_SOURCES_HINT
    } else if has_sources(root) {
        "run the checkout through plain `kb`, which selects the engine built from the checkout's own engine sources (`kb engine info` shows which runtime serves it); normal commands never build implicitly: a missing runtime is reported as RUNTIME_NOT_BOOTSTRAPPED and is created explicitly with `kb engine install` or `kb engine bootstrap`"
    } else {
        "this KB checkout has no engine sources, so the installed kb serves it: update kb (`kb self update`) when it is the older one, else update core/release.toml, core/templates and core/skills together to the release of this kb"
    }
}

/// How to read a snapshot that needs another engine than the one running for the KB
/// checkout at `root` (`UPDATE_REQUIRED`).
pub fn snapshot_hint(root: &Path) -> &'static str {
    if has_sources(root) {
        "update the KB checkout to that revision through review, then get the runtime of its engine explicitly with `kb engine install` or `kb engine bootstrap` (kb never builds implicitly), or select --snapshot pinned"
    } else {
        "this KB checkout has no engine sources, so the installed kb reads every snapshot: update kb (`kb self update`) when it is older than the core/release.toml of that revision, else update that file through review, or select --snapshot pinned"
    }
}

/// Versions compiled into this binary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompiledVersions {
    pub engine_version: &'static str,
    pub document_schema: u32,
    pub protocol: u32,
    pub index_schema: u32,
    pub skill_protocol: u32,
    pub parser_version: u32,
    /// The engine fingerprint of the sources this binary was built from (`build.rs`).
    pub build_fingerprint: &'static str,
}

impl CompiledVersions {
    pub fn current() -> Self {
        CompiledVersions {
            engine_version: ENGINE_VERSION,
            document_schema: DOCUMENT_SCHEMA,
            protocol: PROTOCOL,
            index_schema: INDEX_SCHEMA,
            skill_protocol: SKILL_PROTOCOL,
            parser_version: PARSER_VERSION,
            build_fingerprint: BUILD_FINGERPRINT,
        }
    }
}

/// Verify that the running binary serves the KB checkout at `root` with the manifest
/// `local`. With engine sources in the checkout a mismatch means the runtime cache is stale
/// or a foreign binary is used; without them the installed kb is too old or too new.
pub fn check_runtime(local: &ReleaseManifest, root: &Path) -> Result<()> {
    let mm = local.incompatibilities(root);
    if mm.is_empty() {
        return Ok(());
    }
    Err(KbError::new(
        ErrorCode::RuntimeIncompatible,
        "the running kb binary does not match the local engine manifest",
    )
    .with_details(json!({
        "mismatches": mm.iter().map(|(f, m, r)| json!({"field": f, "manifest": m, "runtime": r})).collect::<Vec<_>>()
    }))
    .with_hint(runtime_hint(root)))
}

/// Verify that a snapshot's manifest is served by the engine running for the KB checkout at
/// `root`. Any difference in engine version (unless the checkout has no engine sources) or
/// contract versions means the snapshot needs a coordinated update.
pub fn check_snapshot_compat(
    snapshot: &ReleaseManifest,
    revision: &str,
    root: &Path,
) -> Result<()> {
    let mm: Vec<_> = snapshot
        .incompatibilities(root)
        .into_iter()
        .filter(|(f, _, _)| f != "skill_protocol")
        .collect();
    if mm.is_empty() {
        return Ok(());
    }
    Err(KbError::new(
        ErrorCode::UpdateRequired,
        format!("snapshot {revision} requires a different engine than the running runtime"),
    )
    .with_details(json!({
        "revision": revision,
        "mismatches": mm.iter().map(|(f, m, r)| json!({"field": f, "snapshot": m, "runtime": r})).collect::<Vec<_>>()
    }))
    .with_hint(snapshot_hint(root)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_root() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn repo_manifest() -> String {
        std::fs::read_to_string(repo_root().join(MANIFEST_PATH)).unwrap()
    }

    #[test]
    fn repository_manifest_matches_compiled_versions() {
        let m = ReleaseManifest::parse(&repo_manifest()).unwrap();
        assert!(m.mismatches(&CompiledVersions::current()).is_empty());
        check_runtime(&m, &repo_root()).unwrap();
    }

    #[test]
    fn toolchain_pin_matches_rust_toolchain_file() {
        let m = ReleaseManifest::parse(&repo_manifest()).unwrap();
        let tc = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../rust-toolchain.toml"
        ))
        .unwrap();
        let v: toml::Table = toml::from_str(&tc).unwrap();
        assert_eq!(
            v["toolchain"]["channel"].as_str().unwrap(),
            m.rust_toolchain
        );
    }

    #[test]
    fn snapshot_with_other_engine_requires_update() {
        let mut m = ReleaseManifest::parse(&repo_manifest()).unwrap();
        m.engine_version = "99.0.0".into();
        let err = check_snapshot_compat(&m, "abc", &repo_root()).unwrap_err();
        assert_eq!(err.code, ErrorCode::UpdateRequired);
    }

    #[test]
    fn without_engine_sources_only_the_contract_versions_count() {
        let kb = tempfile::tempdir().unwrap();
        let mut m = ReleaseManifest::parse(&repo_manifest()).unwrap();
        m.engine_version = "99.0.0".into();
        check_runtime(&m, kb.path()).unwrap();
        check_snapshot_compat(&m, "abc", kb.path()).unwrap();
        for change in [
            |m: &mut ReleaseManifest| m.document_schema += 1,
            |m: &mut ReleaseManifest| m.protocol += 1,
            |m: &mut ReleaseManifest| m.index_schema += 1,
            |m: &mut ReleaseManifest| m.skill_protocol += 1,
        ] {
            let mut m = m.clone();
            change(&mut m);
            let err = check_runtime(&m, kb.path()).unwrap_err();
            assert_eq!(err.code, ErrorCode::RuntimeIncompatible);
            assert_eq!(err.details["mismatches"].as_array().unwrap().len(), 1);
            let hint = err.hint.unwrap();
            assert!(hint.contains("kb self update"), "{hint}");
            assert!(!hint.contains("bootstrap"), "{hint}");
        }
    }

    #[test]
    fn version_output_carries_the_build_fingerprint() {
        let v = serde_json::to_value(CompiledVersions::current()).unwrap();
        assert_eq!(v["build_fingerprint"], BUILD_FINGERPRINT);
        assert!(!BUILD_FINGERPRINT.is_empty());
    }

    #[test]
    fn recovery_hints_name_the_explicit_bootstrap() {
        let mut m = ReleaseManifest::parse(&repo_manifest()).unwrap();
        m.engine_version = "99.0.0".into();
        let errors = [
            check_runtime(&m, &repo_root()).unwrap_err(),
            check_snapshot_compat(&m, "abc", &repo_root()).unwrap_err(),
        ];
        for err in errors {
            let hint = err.hint.unwrap();
            assert!(hint.contains("kb engine bootstrap"), "{hint}");
            assert!(hint.contains("never build"), "{hint}");
        }
    }

    #[test]
    fn unknown_manifest_fields_rejected() {
        let text = repo_manifest() + "\nsurprise = 1\n";
        assert!(ReleaseManifest::parse(&text).is_err());
    }
}
