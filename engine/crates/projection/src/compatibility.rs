//! Shared compatibility policy for the picker, actual save opens and lazy chat agents.
//! Schema migrations and file I/O stay with the owner of the database.
use api::views::VersionChange;
pub use api::views::VersionStamp;
use semver::{Version, VersionReq};

/// App releases and release tags use the same SemVer order. Build metadata
/// does not affect precedence.
pub fn release(text: &str) -> Option<Version> {
    let text = text.trim();
    let mut version = Version::parse(text.strip_prefix(['v', 'V']).unwrap_or(text)).ok()?;
    version.build = semver::BuildMetadata::EMPTY;
    Some(version)
}

fn matches(range: &str, release: Option<&str>) -> bool {
    let Some(version) = release.and_then(|v| Version::parse(v.trim()).ok()) else {
        return false;
    };
    range.len() <= 256 && VersionReq::parse(range).is_ok_and(|r| r.matches(&version))
}

/// Files without a pack binding predate release ranges. Bind them on first use.
/// A declared range on either side must allow the other release.
pub fn pack_conflict(saved: &VersionStamp, running: &VersionStamp) -> Option<VersionChange> {
    let name = saved.pack.as_deref().filter(|s| !s.is_empty());
    if let (Some(previous), Some(current)) = (name, &running.pack)
        && previous != current
    {
        return Some(VersionChange::OtherPack);
    }
    if saved.pack_range.as_deref().is_some_and(|range| {
        name.is_none() || running.pack.is_none() || !matches(range, running.pack_version.as_deref())
    }) || (name.is_some()
        && running
            .pack_range
            .as_deref()
            .is_some_and(|range| !matches(range, saved.pack_version.as_deref())))
    {
        return Some(VersionChange::PackOutOfRange);
    }
    None
}

/// Fields to commit as a unit after compatibility was checked. A pack with
/// no explicit policy must not silently clear an existing restriction.
pub fn binding<'a>(
    saved: &'a VersionStamp,
    current: &'a VersionStamp,
) -> Result<Option<world::meta::PackStamp<'a>>, VersionChange> {
    if let Some(change) = pack_conflict(saved, current) {
        return Err(change);
    }
    Ok(current.pack.as_deref().map(|name| world::meta::PackStamp {
        name,
        version: current.pack_version.as_deref().unwrap_or_default(),
        range: current
            .pack_range
            .as_deref()
            .or(saved.pack_range.as_deref()),
        fingerprint: current.pack_fingerprint.as_deref(),
    }))
}

pub fn stamp_view(s: world::meta::Stamp) -> VersionStamp {
    VersionStamp {
        app: s.app,
        pack: s.pack,
        pack_version: s.pack_version,
        pack_range: s.pack_range,
        pack_fingerprint: s.pack_fingerprint,
        schema: u32::try_from(s.schema).unwrap_or(0),
    }
}

#[cfg(feature = "corpus")]
pub fn running(manifest: Option<&folio::Manifest>) -> VersionStamp {
    VersionStamp {
        app: Some(api::VERSION.to_owned()),
        pack: manifest.map(|m| m.pack.clone()),
        pack_version: manifest.map(|m| m.pack_version.trim().to_owned()),
        pack_range: manifest.and_then(|m| m.chat_versions.saves.clone()),
        pack_fingerprint: manifest
            .map(|m| m.build_fingerprint.clone())
            .filter(|s| !s.is_empty()),
        schema: world::SCHEMA_VERSION as u32,
    }
}

/// Search consumers never start a chat. Validate both the foreground corpus
/// and the independently opened index used by the agent.
#[cfg(feature = "corpus")]
pub fn check_chat(m: &folio::Manifest) -> folio::Result<()> {
    if let Some(req) = &m.chat_versions.app
        && !matches(req, Some(api::VERSION))
    {
        return Err(folio::Error::UnmetRequirement {
            requirement: format!("app {req} (running {})", api::VERSION),
        });
    }
    if let Some(req) = &m.chat_versions.saves
        && (m.pack.trim().is_empty() || !matches(req, Some(&m.pack_version)))
    {
        return Err(folio::Error::UnmetRequirement {
            requirement: format!("save releases {req} (pack {})", m.pack_version),
        });
    }
    Ok(())
}
