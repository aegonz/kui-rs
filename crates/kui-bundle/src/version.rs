//! The package's version in the two forms an Info.plist takes.
//!
//! Apple reads `CFBundleShortVersionString` and `CFBundleVersion` as one to
//! three non-negative integers joined by `.`. A SemVer pre-release
//! (`1.0.0-alpha.1`) or build metadata (`+a1b2`) is not that form, so the
//! tool maps the package's version:
//!
//! - **`CFBundleShortVersionString`** is `major.minor.patch`. The
//!   pre-release and the build metadata are left out.
//! - **`CFBundleVersion`**, unless the bundle table sets `build`, is
//!   `major.minor.T`. `T` is the patch times 100 000, plus a stage digit
//!   times 10 000, plus the pre-release's number. The stage digit is 1 for
//!   `alpha.N`, 2 for `beta.N`, 3 for `rc.N` and 9 for a release, whose
//!   number is 0. Read in decimal, `T` is the patch, the stage digit, then
//!   the number in four digits.
//!
//! | Version | Short version | Build |
//! |---|---|---|
//! | `1.0.0-alpha.1` | `1.0.0` | `1.0.10001` |
//! | `1.0.0-beta.2` | `1.0.0` | `1.0.20002` |
//! | `1.0.0-rc.10` | `1.0.0` | `1.0.30010` |
//! | `1.0.0` | `1.0.0` | `1.0.90000` |
//! | `0.32.1` | `0.32.1` | `0.32.190000` |
//!
//! The build keeps SemVer's order: a later version gets a greater build,
//! compared integer by integer, as LaunchServices and an updater compare
//! them. `rc.10` comes after `rc.9`, each stage after the one before, and a
//! release after its own pre-releases. Build metadata has no order in
//! SemVer, so it changes neither form.
//!
//! Why not `major.minor.patch` for the build as well: 1.0.0 and all its
//! pre-releases would then share one build, so LaunchServices (which picks
//! among copies of one bundle id) and an updater (which compares builds)
//! could not tell them apart. Why a release is not plain `1.0.0`: three
//! integers leave no room below `1.0.0` for its pre-releases that is still
//! above every `0.x` release. So the third integer carries the stage, and a
//! release takes the highest stage digit.
//!
//! Any other pre-release (`dev`, `alpha` with no number, `alpha.1.2`), a
//! number over 9999, or a patch over 21 473 has no derived build. The patch
//! limit keeps `T` at most 2 147 483 647, the largest integer a 32-bit
//! signed reader holds. The tool refuses such a version unless the table
//! sets `build`.

/// The pre-releases a derived build encodes, each with its stage digit, in
/// SemVer's order (`alpha` < `beta` < `rc`, compared as ASCII).
pub const STAGES: [(&str, u64); 3] = [("alpha", 1), ("beta", 2), ("rc", 3)];

/// A release's stage digit: above every pre-release's.
pub const RELEASE_STAGE: u64 = 9;

/// The largest pre-release number a derived build holds: four digits.
pub const MAX_NUMBER: u64 = 9_999;

/// The largest patch a derived build holds: its release's `T`,
/// 2 147 390 000, is the largest under `i32::MAX`.
pub const MAX_PATCH: u64 = 21_473;

/// A package version as SemVer writes it: `major.minor.patch`, then an
/// optional `-pre-release` and `+build metadata`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemVer<'a> {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// The pre-release, without its `-`; empty for a release.
    pub pre: &'a str,
}

impl<'a> SemVer<'a> {
    /// Splits `text`. `None` when `major.minor.patch` is not SemVer's
    /// (three integers, no leading zero), or a `-` or `+` has nothing
    /// after it. The build metadata is dropped: SemVer gives it no order.
    pub fn parse(text: &'a str) -> Option<Self> {
        let (rest, metadata) = match text.split_once('+') {
            Some((rest, metadata)) => (rest, Some(metadata)),
            None => (text, None),
        };
        if metadata == Some("") {
            return None;
        }
        let (core, pre) = match rest.split_once('-') {
            Some((_, "")) => return None,
            Some((core, pre)) => (core, pre),
            None => (rest, ""),
        };
        let mut parts = core.split('.');
        let major = numeric(parts.next()?)?;
        let minor = numeric(parts.next()?)?;
        let patch = numeric(parts.next()?)?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            pre,
        })
    }

    /// `CFBundleShortVersionString`: `major.minor.patch`.
    pub fn short(&self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }

    /// `CFBundleVersion` when the table sets no `build`:
    /// `major.minor.T`, as the module's docs describe. `Err` says why this
    /// version has none.
    pub fn build(&self) -> Result<String, &'static str> {
        let (stage, number) = if self.pre.is_empty() {
            (RELEASE_STAGE, 0)
        } else {
            let (name, number) = self
                .pre
                .split_once('.')
                .and_then(|(name, number)| Some((name, numeric(number)?)))
                .ok_or(UNKNOWN_PRE_RELEASE)?;
            let stage = STAGES
                .iter()
                .find_map(|&(stage, digit)| (stage == name).then_some(digit))
                .ok_or(UNKNOWN_PRE_RELEASE)?;
            if number > MAX_NUMBER {
                return Err(
                    "the pre-release's number is at most 9999 in a derived build, so set `build`",
                );
            }
            (stage, number)
        };
        if self.patch > MAX_PATCH {
            return Err(
                "the patch is over 21473, so the derived build's third integer could pass \
                 2147483647, the largest a 32-bit reader holds; set `build`",
            );
        }
        let third = self.patch * 100_000 + stage * 10_000 + number;
        Ok(format!("{}.{}.{third}", self.major, self.minor))
    }
}

/// Why a pre-release other than `alpha.N`, `beta.N` or `rc.N` has no
/// derived build.
const UNKNOWN_PRE_RELEASE: &str = "a derived build encodes a pre-release of alpha.N, beta.N or \
                                   rc.N only (N a number), so set `build`";

/// A SemVer numeric identifier: ASCII digits, no leading zero but `0`.
fn numeric(text: &str) -> Option<u64> {
    let digits = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if !digits || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    text.parse().ok()
}

/// Apple's version form, which a `build` the table sets must have: one to
/// three integers of ASCII digits joined by `.` (a leading zero is allowed;
/// Apple ignores it).
pub fn is_bundle_version(text: &str) -> bool {
    let parts = text.split('.');
    (1..=3).contains(&parts.clone().count())
        && parts
            .into_iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}
