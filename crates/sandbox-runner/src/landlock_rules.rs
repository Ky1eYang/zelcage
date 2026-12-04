//! Landlock ruleset applied by `zelcage-sandbox-init` *inside* bwrap, right
//! before exec'ing zellij. Irreversible for the process tree.

use std::path::PathBuf;

use landlock::{
    ABI, Access, AccessFs, CompatLevel, Compatible, RestrictionStatus, Ruleset, RulesetAttr,
    RulesetCreatedAttr, RulesetError, path_beneath_rules,
};

/// Highest ABI we know about; older kernels degrade best-effort.
const TARGET_ABI: ABI = ABI::V6;

/// Restricts the calling thread (and all future children) to the given paths.
pub fn restrict(ro: &[PathBuf], rw: &[PathBuf]) -> Result<RestrictionStatus, RulesetError> {
    Ruleset::default()
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(TARGET_ABI))?
        .create()?
        .add_rules(path_beneath_rules(ro, AccessFs::from_read(TARGET_ABI)))?
        .add_rules(path_beneath_rules(rw, AccessFs::from_all(TARGET_ABI)))?
        .restrict_self()
}
