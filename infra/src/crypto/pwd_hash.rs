//! `pwd_hash`-based library passwords (Seafile 11, `ENCRYPTED_LIBRARY_PWD_HASH_ALGO`).
//!
//! Up to Seafile 10 an encrypted library stored a `magic` re-derived with PBKDF2-SHA256
//! at 1000 iterations. Seafile 11 added a configurable verifier, `pwd_hash`, computed
//! from `repo_id + password` with a named algorithm. A `pwd_hash` library carries **no**
//! `magic`, so every check goes through this module. The names must stay lowercase and
//! exact (the desktop client compares them verbatim): `pbkdf2_sha256` takes an iteration
//! count, `argon2id` takes `time_cost,memory_cost,parallelism`.
//!
//! The v1/v2 salt is 8 fixed magic bytes followed by 24 zeros: `pwd_hash_derive_key()`
//! parses a NUL-terminated 8-byte hex string as 32 bytes, while `seafile_derive_key()`'s
//! v2 `magic` branch hashes the 8 bytes only — the two salts differ on purpose.

use std::sync::LazyLock;

use argon2::{Algorithm, Argon2, Params, Version};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;

use crate::crypto::key_derivation::{CryptoError, MAGIC_SALT};

/// seafile-server's `PWD_HASH_PDKDF2` (`common/password-hash.h`).
pub const ALGO_PBKDF2_SHA256: &str = "pbkdf2_sha256";
/// seafile-server's `PWD_HASH_ARGON2ID` (`common/password-hash.h`).
pub const ALGO_ARGON2ID: &str = "argon2id";

/// `parse_pbkdf2_sha256_params()` fallback.
pub const PBKDF2_DEFAULT_ITERATIONS: u32 = 1000;
/// `parse_argon2id_params()` fallback, as `(time_cost, memory_cost, parallelism)`.
pub const ARGON2ID_DEFAULT_PARAMS: (u32, u32, u32) = (2, 102_400, 8);

// Resource bounds (deliberate deviation from upstream).
//
// Upstream validates only the algorithm name and length. Parameters are chosen by
// the client and replayed on every check, so an unbounded value is a resource-
// exhaustion primitive (`2,4294967295,8` allocates terabytes). Bound the *parsed*
// values so the desktop client sending the algorithm name still lands on defaults.
//
// Two sets of bounds:
//
// * [`validate_params`] — the **absolute** ceiling, applied when verifying a
//   library that is already stored. It is deliberately wider than the policy
//   ceiling so a library created before the policy existed keeps working; only
//   values no client could plausibly have chosen are refused (fail closed).
// * [`validate_policy_params`] — the **creation policy**, applied when a library
//   is created or when operator configuration advertises KDF parameters. It is
//   comfortably above every official client's defaults (PBKDF2 1000; Argon2id
//   `2,102400,8`) while keeping one check within about a second of CPU.

/// Absolute upper bound for a `pbkdf2_sha256` iteration count (stored libraries).
pub const MAX_PBKDF2_ITERATIONS: u32 = 10_000_000;
/// Absolute upper bound for Argon2id `time_cost` (stored libraries).
pub const MAX_ARGON2_T_COST: u32 = 16;
/// Absolute upper bound for Argon2id `memory_cost` (KiB), i.e. 512 MiB (stored libraries).
pub const MAX_ARGON2_M_COST_KIB: u32 = 524_288;
/// Absolute upper bound for Argon2id `parallelism` (stored libraries).
pub const MAX_ARGON2_P_COST: u32 = 16;
/// Absolute upper bound for `memory_cost × time_cost` in KiB-passes (stored libraries).
pub const MAX_ARGON2_MEMORY_TIME_KIB_PASSES: u64 = 8_388_608;

/// Creation-policy upper bound for a `pbkdf2_sha256` iteration count.
pub const POLICY_MAX_PBKDF2_ITERATIONS: u32 = 1_000_000;
/// Creation-policy upper bound for Argon2id `time_cost`.
pub const POLICY_MAX_ARGON2_T_COST: u32 = 4;
/// Creation-policy upper bound for Argon2id `memory_cost` (KiB), i.e. 256 MiB.
pub const POLICY_MAX_ARGON2_M_COST_KIB: u32 = 262_144;
/// Creation-policy upper bound for Argon2id `parallelism`.
pub const POLICY_MAX_ARGON2_P_COST: u32 = 8;
/// Creation-policy upper bound for `memory_cost × time_cost` in KiB-passes.
pub const POLICY_MAX_ARGON2_MEMORY_TIME_KIB_PASSES: u64 = 1_048_576;

/// How many encrypted-library KDFs may run at once, process-wide.
///
/// The work is CPU-bound and, for Argon2id, can allocate hundreds of MiB; running
/// it on a tokio worker thread (or unbounded on the blocking pool) let any
/// authenticated account stall the whole server by creating a library with a
/// large cost. Two in flight bounds both the CPU and the peak memory, and
/// queueing here is what keeps the rest of the server responsive.
const MAX_CONCURRENT_REPO_KDFS: usize = 2;

/// Gate shared by [`derive_pwd_hash_async`] and [`verify_pwd_hash_async`].
///
/// Separate from the account-password gate: this path is reachable from ordinary
/// authenticated requests, while the account gate fronts login/reset.
static KDF_GATE: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(MAX_CONCURRENT_REPO_KDFS));

/// Whether `algo` is one of the two algorithms seafile implements.
pub fn is_supported_algo(algo: &str) -> bool {
    algo == ALGO_PBKDF2_SHA256 || algo == ALGO_ARGON2ID
}

/// C `atoi()`/`atoll()` semantics: skip whitespace, optional sign, digits, stop at
/// the first non-digit; 0 when there is no number.
///
/// Faithful on purpose: the desktop client sends the *algorithm name* in
/// `pwd_hash_params`, and upstream turns `"pbkdf2_sha256"` into 0 (the default).
fn c_atoi(s: &str) -> i64 {
    let bytes = s.as_bytes();
    let mut i = 0;
    // C isspace(): space, \t, \n, \v, \f, \r
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    let mut negative = false;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        negative = bytes[i] == b'-';
        i += 1;
    }
    let start = i;
    let mut value: i64 = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        value = value
            .saturating_mul(10)
            .saturating_add((bytes[i] - b'0') as i64);
        i += 1;
    }
    if i == start {
        return 0;
    }
    if negative { -value } else { value }
}

/// Saturate a `c_atoi()` result; [`validate_params`] rejects the overflow.
fn positive_or(default: u32, value: i64) -> u32 {
    if value <= 0 {
        default
    } else {
        u32::try_from(value).unwrap_or(u32::MAX)
    }
}

/// `parse_pbkdf2_sha256_params()`: `None` or a non-positive parse means 1000.
pub fn parse_pbkdf2_params(params: Option<&str>) -> u32 {
    match params {
        None => PBKDF2_DEFAULT_ITERATIONS,
        Some(s) => positive_or(PBKDF2_DEFAULT_ITERATIONS, c_atoi(s)),
    }
}

/// `parse_argon2id_params()`: `"t,m,p"`. A string that does not split into three
/// fields falls back to the default triple; each non-positive field falls back to
/// its own default. `g_strsplit(s, ",", 3)` stops after three fields, so
/// `"1,2,3,4"` yields `("1", "2", "3,4")` and `atoll("3,4")` is 3.
pub fn parse_argon2id_params(params: Option<&str>) -> (u32, u32, u32) {
    let (default_t, default_m, default_p) = ARGON2ID_DEFAULT_PARAMS;
    let Some(s) = params else {
        return (default_t, default_m, default_p);
    };
    let fields: Vec<&str> = s.splitn(3, ',').collect();
    if fields.len() != 3 {
        return (default_t, default_m, default_p);
    }
    (
        positive_or(default_t, c_atoi(fields[0].trim())),
        positive_or(default_m, c_atoi(fields[1].trim())),
        positive_or(default_p, c_atoi(fields[2].trim())),
    )
}

/// One set of parameter ceilings.
#[derive(Clone, Copy)]
struct ParamsLimits {
    pbkdf2_iterations: u32,
    argon2_t_cost: u32,
    argon2_m_cost_kib: u32,
    argon2_p_cost: u32,
    argon2_memory_time_kib_passes: u64,
}

/// Ceilings for verifying an *already stored* library: wide enough for any
/// plausible historical value, narrow enough to bound one check.
const ABSOLUTE_LIMITS: ParamsLimits = ParamsLimits {
    pbkdf2_iterations: MAX_PBKDF2_ITERATIONS,
    argon2_t_cost: MAX_ARGON2_T_COST,
    argon2_m_cost_kib: MAX_ARGON2_M_COST_KIB,
    argon2_p_cost: MAX_ARGON2_P_COST,
    argon2_memory_time_kib_passes: MAX_ARGON2_MEMORY_TIME_KIB_PASSES,
};

/// Ceilings for creating a library or saving operator configuration.
const POLICY_LIMITS: ParamsLimits = ParamsLimits {
    pbkdf2_iterations: POLICY_MAX_PBKDF2_ITERATIONS,
    argon2_t_cost: POLICY_MAX_ARGON2_T_COST,
    argon2_m_cost_kib: POLICY_MAX_ARGON2_M_COST_KIB,
    argon2_p_cost: POLICY_MAX_ARGON2_P_COST,
    argon2_memory_time_kib_passes: POLICY_MAX_ARGON2_MEMORY_TIME_KIB_PASSES,
};

/// Reject an unsupported algorithm or out-of-range parameters at the **absolute**
/// ceiling: used before verifying a stored hash. A library created under a tighter
/// policy (or by an old release) keeps verifying here.
pub fn validate_params(algo: &str, params: Option<&str>) -> Result<(), String> {
    validate_with_limits(algo, params, ABSOLUTE_LIMITS, "supported maximum")
}

/// Reject an unsupported algorithm or parameters above the **creation policy**:
/// used when a client creates a library, when the server hashes a bare password,
/// when operator configuration advertises `pwd_hash` parameters, and when the
/// settings page saves them.
pub fn validate_policy_params(algo: &str, params: Option<&str>) -> Result<(), String> {
    validate_with_limits(algo, params, POLICY_LIMITS, "server policy maximum")
}

fn validate_with_limits(
    algo: &str,
    params: Option<&str>,
    limits: ParamsLimits,
    ceiling_name: &str,
) -> Result<(), String> {
    match algo {
        ALGO_PBKDF2_SHA256 => {
            let iterations = parse_pbkdf2_params(params);
            if iterations > limits.pbkdf2_iterations {
                return Err(format!(
                    "pbkdf2_sha256 iterations = {iterations} exceeds the {ceiling_name} of \
                     {}",
                    limits.pbkdf2_iterations
                ));
            }
            Ok(())
        }
        ALGO_ARGON2ID => {
            let (t, m, p) = parse_argon2id_params(params);
            if t > limits.argon2_t_cost {
                return Err(format!(
                    "argon2id time_cost = {t} exceeds the {ceiling_name} of {}",
                    limits.argon2_t_cost
                ));
            }
            if m > limits.argon2_m_cost_kib {
                return Err(format!(
                    "argon2id memory_cost = {m} KiB exceeds the {ceiling_name} of {} KiB",
                    limits.argon2_m_cost_kib
                ));
            }
            if p > limits.argon2_p_cost {
                return Err(format!(
                    "argon2id parallelism = {p} exceeds the {ceiling_name} of {}",
                    limits.argon2_p_cost
                ));
            }
            // `Params::new` also requires `m_cost >= 8 * p_cost`; let it report that.
            if m < 8u32.saturating_mul(p) {
                return Err(format!(
                    "argon2id memory_cost = {m} KiB is too small for parallelism = {p}"
                ));
            }
            // Both maxima can hold while the product is minutes of CPU, so bound the work.
            let kib_passes = u64::from(m) * u64::from(t);
            if kib_passes > limits.argon2_memory_time_kib_passes {
                return Err(format!(
                    "argon2id memory_cost × time_cost = {kib_passes} KiB-passes exceeds the \
                     {ceiling_name} of {} (m_cost = {m}, t_cost = {t})",
                    limits.argon2_memory_time_kib_passes
                ));
            }
            Ok(())
        }
        other => Err(format!("unsupported pwd_hash algorithm: {other}")),
    }
}

/// The 32-byte salt `pwd_hash_derive_key()` actually sees (see the module docs).
fn pwd_hash_salt(enc_version: i32, repo_salt: &str) -> Result<[u8; 32], CryptoError> {
    let mut salt = [0u8; 32];
    if enc_version <= 2 {
        salt[..8].copy_from_slice(&MAGIC_SALT);
        return Ok(salt);
    }
    let decoded = hex::decode(repo_salt).map_err(|e| CryptoError::InvalidSalt(e.to_string()))?;
    if decoded.len() != 32 {
        return Err(CryptoError::InvalidSalt(format!(
            "pwd_hash needs the 64-hex-char library salt (32 bytes), got {} bytes",
            decoded.len()
        )));
    }
    salt.copy_from_slice(&decoded);
    Ok(salt)
}

/// Compute `pwd_hash` like `seafile_generate_pwd_hash()`. The input is the bare
/// `repo_id + password` byte string — no NUL terminator is hashed.
pub fn derive_pwd_hash(
    repo_id: &str,
    password: &str,
    enc_version: i32,
    repo_salt: &str,
    algo: &str,
    params: Option<&str>,
) -> Result<String, CryptoError> {
    let salt = pwd_hash_salt(enc_version, repo_salt)?;
    let input = format!("{repo_id}{password}");

    let key: [u8; 32] = match algo {
        ALGO_PBKDF2_SHA256 => {
            let iterations = parse_pbkdf2_params(params);
            let mut key = [0u8; 32];
            pbkdf2::pbkdf2_hmac::<Sha256>(input.as_bytes(), &salt, iterations, &mut key);
            key
        }
        ALGO_ARGON2ID => {
            // C's arg order is (t_cost, memory_cost, parallelism); `Params::new` takes memory first.
            let (t_cost, m_cost, p_cost) = parse_argon2id_params(params);
            let argon_params = Params::new(m_cost, t_cost, p_cost, Some(32))
                .map_err(|e| CryptoError::HashFailed(format!("invalid argon2id params: {e}")))?;
            let mut key = [0u8; 32];
            Argon2::new(Algorithm::Argon2id, Version::V0x13, argon_params)
                .hash_password_into(input.as_bytes(), &salt, &mut key)
                .map_err(|e| CryptoError::HashFailed(format!("argon2id failed: {e}")))?;
            key
        }
        other => return Err(CryptoError::UnsupportedAlgo(other.to_string())),
    };

    Ok(hex::encode(key))
}

/// Check a password against a stored `pwd_hash`
/// (`seafile_pwd_hash_verify_repo_passwd()`). Fails closed: an unsupported
/// algorithm or out-of-range stored parameters return `false`.
pub fn verify_pwd_hash(
    repo_id: &str,
    password: &str,
    enc_version: i32,
    repo_salt: &str,
    stored_pwd_hash: &str,
    algo: &str,
    params: Option<&str>,
) -> bool {
    if validate_params(algo, params).is_err() {
        return false;
    }
    let computed = match derive_pwd_hash(repo_id, password, enc_version, repo_salt, algo, params) {
        Ok(h) => h,
        Err(_) => return false,
    };
    // Constant-time comparison; the hash itself is password-equivalent.
    Sha256::digest(computed.as_bytes())
        .as_slice()
        .ct_eq(Sha256::digest(stored_pwd_hash.as_bytes()).as_slice())
        .into()
}

/// What an asynchronous verification concluded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyOutcome {
    /// The password matched the stored verifier.
    Match,
    /// The password did not match (including a malformed stored hash).
    Mismatch,
    /// The stored algorithm/parameters cannot be verified on this server; the
    /// caller must report this rather than pretending it was a wrong password.
    Unsupported(String),
}

/// Derive a `pwd_hash` on the blocking pool behind [`KDF_GATE`].
///
/// The KDF is CPU-bound (and, for Argon2id, allocates its memory cost), so it must
/// never run inline on an async worker. Owned arguments keep the blocking closure
/// free of borrowed state.
pub async fn derive_pwd_hash_async(
    repo_id: String,
    password: String,
    enc_version: i32,
    repo_salt: String,
    algo: String,
    params: Option<String>,
) -> Result<String, CryptoError> {
    let _permit = KDF_GATE.acquire().await.ok();
    tokio::task::spawn_blocking(move || {
        derive_pwd_hash(
            &repo_id,
            &password,
            enc_version,
            &repo_salt,
            &algo,
            params.as_deref(),
        )
    })
    .await
    .map_err(|error| CryptoError::HashFailed(format!("pwd_hash task failed: {error}")))?
}

/// Verify a password against a stored `pwd_hash` on the blocking pool behind
/// [`KDF_GATE`], distinguishing "wrong password" from "parameters this server
/// refuses to run".
pub async fn verify_pwd_hash_async(
    repo_id: String,
    password: String,
    enc_version: i32,
    repo_salt: String,
    stored_pwd_hash: String,
    algo: String,
    params: Option<String>,
) -> VerifyOutcome {
    let _permit = KDF_GATE.acquire().await.ok();
    let outcome = tokio::task::spawn_blocking(move || {
        if let Err(why) = validate_params(&algo, params.as_deref()) {
            return VerifyOutcome::Unsupported(why);
        }
        if verify_pwd_hash(
            &repo_id,
            &password,
            enc_version,
            &repo_salt,
            &stored_pwd_hash,
            &algo,
            params.as_deref(),
        ) {
            VerifyOutcome::Match
        } else {
            VerifyOutcome::Mismatch
        }
    })
    .await;
    match outcome {
        Ok(outcome) => outcome,
        Err(error) => VerifyOutcome::Unsupported(format!("pwd_hash task failed: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO_ID: &str = "11111111-1111-1111-1111-111111111111";
    const PASSWORD: &str = "hunter2";
    const SALT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SALT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    /// Golden outputs captured with an independent driver, cross-checked with
    /// `openssl kdf ... PBKDF2` (see the module docs for the salt subtlety).
    #[test]
    fn test_derive_pwd_hash_pbkdf2_matches_golden_vectors() {
        let cases: &[(i32, &str, Option<&str>, &str)] = &[
            (
                2,
                "",
                None,
                "5358432032aca60b6e828950082a1afa3dff0cce09fd11ac1d36d0b889fac294",
            ),
            (
                2,
                "",
                Some("5000"),
                "018927c478bd10359994dc351f0376f3e3fae55032d536fcb0e4684f7ddad5d6",
            ),
            (
                4,
                SALT_A,
                None,
                "30a70fcc53e723b332068ec4037f3f5b853b89771a4ebdf8e088fec462d1ab3b",
            ),
            (
                4,
                SALT_A,
                Some("2500"),
                "a9858e6e5059827780da92c5c0c97a27e58f347653d60f18cbaad0d6721b7965",
            ),
            (
                4,
                SALT_B,
                Some("12000"),
                "408f7c4d02a3e7e3957e6849b2fe129ca83e3257fc9be8ea25194ac48760da5a",
            ),
        ];
        for (enc_version, salt, params, expected) in cases {
            let got = derive_pwd_hash(
                REPO_ID,
                PASSWORD,
                *enc_version,
                salt,
                ALGO_PBKDF2_SHA256,
                *params,
            )
            .unwrap();
            assert_eq!(got, *expected, "enc={enc_version} params={params:?}");
        }
    }

    /// The desktop client sends the algorithm name where parameters belong, so this
    /// must parse to the 1000-iteration default rather than failing.
    #[test]
    fn test_pbkdf2_params_that_are_an_algorithm_name_fall_back_to_default() {
        assert_eq!(parse_pbkdf2_params(Some("pbkdf2_sha256")), 1000);
        assert_eq!(parse_pbkdf2_params(None), 1000);
        assert_eq!(parse_pbkdf2_params(Some("")), 1000);
        assert_eq!(parse_pbkdf2_params(Some("abc")), 1000);
        assert_eq!(parse_pbkdf2_params(Some("0")), 1000);
        assert_eq!(parse_pbkdf2_params(Some("-5")), 1000);
        assert_eq!(parse_pbkdf2_params(Some("5000")), 5000);
        assert_eq!(parse_pbkdf2_params(Some(" 7000")), 7000);
        assert_eq!(parse_pbkdf2_params(Some("8000x")), 8000);
    }

    #[test]
    fn test_parse_argon2id_params_matches_g_strsplit() {
        let defaults = ARGON2ID_DEFAULT_PARAMS;
        assert_eq!(parse_argon2id_params(None), defaults);
        assert_eq!(parse_argon2id_params(Some("argon2id")), defaults);
        assert_eq!(parse_argon2id_params(Some("1,2")), defaults);
        assert_eq!(parse_argon2id_params(Some("1,2,3,4")), (1, 2, 3));
        assert_eq!(parse_argon2id_params(Some(" 2 , 4096 , 8 ")), (2, 4096, 8));
        assert_eq!(parse_argon2id_params(Some("0,0,0")), defaults);
        assert_eq!(parse_argon2id_params(Some("3,,4")), (3, 102_400, 4));
    }

    #[test]
    fn test_validate_params_rejects_out_of_range() {
        assert!(validate_params(ALGO_PBKDF2_SHA256, None).is_ok());
        assert!(validate_params(ALGO_PBKDF2_SHA256, Some("5000")).is_ok());
        assert!(validate_params(ALGO_PBKDF2_SHA256, Some("pbkdf2_sha256")).is_ok());
        assert!(validate_params(ALGO_PBKDF2_SHA256, Some("999999999999")).is_err());
        assert!(validate_params(ALGO_ARGON2ID, None).is_ok());
        assert!(validate_params(ALGO_ARGON2ID, Some("2,4096,1")).is_ok());
        assert!(validate_params(ALGO_ARGON2ID, Some("2,4294967295,8")).is_err());
        assert!(validate_params(ALGO_ARGON2ID, Some("9999999,4096,1")).is_err());
        assert!(validate_params(ALGO_ARGON2ID, Some("2,4096,9999999")).is_err());
        assert!(validate_params(ALGO_ARGON2ID, Some("2,8,8")).is_err());
        // 1 GiB is above the absolute ceiling: no client chooses it, and verifying it
        // would let one library allocate a gigabyte per check.
        assert!(validate_params(ALGO_ARGON2ID, Some("2,1048576,1")).is_err());
        assert!(validate_params(ALGO_ARGON2ID, Some("64,1048576,1")).is_err());
        assert!(validate_params(ALGO_ARGON2ID, Some("16,65536,1")).is_ok());
        assert!(validate_params(ALGO_ARGON2ID, Some("64,65536,1")).is_err());
        assert!(validate_params("PBKDF2", None).is_err());
        assert!(validate_params("scrypt", None).is_err());
    }

    /// The creation policy is much tighter than the absolute verify ceiling (so a
    /// client cannot create a costly library), but still far above every official
    /// client's defaults, including the desktop client's "params is the algorithm
    /// name" quirk.
    #[test]
    fn test_policy_params_are_bounded_and_above_client_defaults() {
        // Official defaults must pass.
        for params in [
            None,
            Some("1000"),
            Some("5000"),
            Some("pbkdf2_sha256"),
            Some("2,102400,8"),
            Some("2,4096,1"),
            Some("argon2id"),
            Some("3,65536,4"),
        ] {
            assert!(
                validate_policy_params(ALGO_PBKDF2_SHA256, params).is_ok()
                    || validate_policy_params(ALGO_ARGON2ID, params).is_ok(),
                "default params {params:?} must pass the policy"
            );
        }
        // Costs no official client sends are refused at creation.
        assert!(validate_policy_params(ALGO_PBKDF2_SHA256, Some("50000000")).is_err());
        assert!(validate_policy_params(ALGO_PBKDF2_SHA256, Some("1000001")).is_err());
        assert!(validate_policy_params(ALGO_ARGON2ID, Some("2,1048576,1")).is_err());
        assert!(validate_policy_params(ALGO_ARGON2ID, Some("8,262144,1")).is_err());
        // At the cap.
        assert!(validate_policy_params(ALGO_PBKDF2_SHA256, Some("1000000")).is_ok());
        assert!(validate_policy_params(ALGO_ARGON2ID, Some("4,262144,1")).is_ok());
        // A stored library that predates the policy still verifies under the wider
        // absolute ceiling; values above that ceiling are refused (fail closed).
        assert!(validate_params(ALGO_PBKDF2_SHA256, Some("5000000")).is_ok());
        assert!(validate_params(ALGO_PBKDF2_SHA256, Some("50000000")).is_err());
        assert!(validate_params(ALGO_ARGON2ID, Some("2,524288,1")).is_ok());
        assert!(validate_params(ALGO_ARGON2ID, Some("2,1048576,1")).is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn async_verify_runs_off_the_executor_behind_the_gate() {
        // A single-worker runtime makes the property observable: if the KDF ran
        // inline on the executor, the sleep below could not fire until it finished.
        let hash =
            derive_pwd_hash(REPO_ID, PASSWORD, 2, "", ALGO_PBKDF2_SHA256, Some("1000")).unwrap();
        let started = std::time::Instant::now();
        let verify = tokio::spawn(verify_pwd_hash_async(
            REPO_ID.to_string(),
            PASSWORD.to_string(),
            2,
            String::new(),
            hash,
            ALGO_PBKDF2_SHA256.to_string(),
            Some("500000".to_string()),
        ));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(
            started.elapsed() < std::time::Duration::from_millis(2000),
            "the timer fired while the KDF was on the blocking pool"
        );
        // The parameters and the stored hash disagree, so the verifier had to run
        // and report a mismatch rather than short-circuiting.
        assert_eq!(verify.await.unwrap(), VerifyOutcome::Mismatch);
    }

    #[tokio::test]
    async fn async_verify_reports_unsupported_parameters_instead_of_mismatch() {
        let hash = "d".repeat(64);
        let outcome = verify_pwd_hash_async(
            REPO_ID.to_string(),
            PASSWORD.to_string(),
            2,
            String::new(),
            hash,
            ALGO_PBKDF2_SHA256.to_string(),
            Some("50000000".to_string()),
        )
        .await;
        assert!(
            matches!(outcome, VerifyOutcome::Unsupported(_)),
            "{outcome:?}"
        );
    }

    /// The salt for `enc_version <= 2` is the 8 fixed bytes followed by 24 zeros — not
    /// the 8 on their own, and not the (unrelated) 8-byte salt `generate_magic` uses.
    #[test]
    fn test_pwd_hash_salt_is_the_8_magic_bytes_plus_24_zeros() {
        let salt = pwd_hash_salt(2, "").unwrap();
        assert_eq!(&salt[..8], &MAGIC_SALT);
        assert!(
            salt[8..].iter().all(|b| *b == 0),
            "the remainder must stay zeroed"
        );
        assert_eq!(pwd_hash_salt(1, "").unwrap(), salt);
        assert_eq!(pwd_hash_salt(2, SALT_A).unwrap(), salt);

        let v4 = pwd_hash_salt(4, SALT_A).unwrap();
        assert_eq!(v4, [0xaa; 32]);
        assert!(pwd_hash_salt(4, "").is_err());
        assert!(pwd_hash_salt(4, "zz").is_err());
    }

    /// Guards the quirk the module docs warn about: hashing only the 8 magic bytes is wrong.
    #[test]
    fn test_v2_salt_is_not_the_bare_eight_bytes() {
        let input = format!("{REPO_ID}{PASSWORD}");
        let mut key = [0u8; 32];
        pbkdf2::pbkdf2_hmac::<Sha256>(input.as_bytes(), &MAGIC_SALT, 1000, &mut key);
        assert_ne!(
            hex::encode(key),
            "5358432032aca60b6e828950082a1afa3dff0cce09fd11ac1d36d0b889fac294"
        );
    }

    /// Golden vectors from OpenSSL 3.5's `ARGON2ID` KDF (`iter`, `memcost`, `lanes`
    /// options; Argon2 v1.3, no secret/ad). OpenSSL derives the tag from `lanes`.
    #[test]
    fn test_derive_pwd_hash_argon2id_matches_openssl() {
        let cases: &[(i32, &str, &str, &str)] = &[
            (
                2,
                "",
                "2,102400,8",
                "bf88876cd14d76401050aa33c7e92af0eccfc77115d65125776cb70ba4d45999",
            ),
            (
                2,
                "",
                "2,4096,1",
                "0a0bdf9253a6c0d63929f571a1cfaaf83d7a29068aea1fd4ee10f1726ee9a3cd",
            ),
            (
                2,
                "",
                "2,4096,2",
                "a19057dbe9ef64fc259fbb88f2c74b11ac70cdeb56c8ac9108e321f44e39a1f2",
            ),
            (
                4,
                SALT_A,
                "2,4096,1",
                "7efa1a3b0c0713da4cacfc5aacc4cd450659023f55156a26920dae232313bfef",
            ),
            (
                4,
                SALT_B,
                "3,65536,4",
                "3779532fade8bf749d30d749f278ca61c800758704ea40b367bc5012212e9d3f",
            ),
        ];
        for (enc_version, salt, params, expected) in cases {
            let got = derive_pwd_hash(
                REPO_ID,
                PASSWORD,
                *enc_version,
                salt,
                ALGO_ARGON2ID,
                Some(params),
            )
            .unwrap();
            assert_eq!(got, *expected, "enc={enc_version} params={params}");
        }
    }

    /// `params_str == NULL` must mean the documented defaults, not the crate's.
    #[test]
    fn test_argon2id_default_params_are_seafiles_not_the_crates() {
        let explicit =
            derive_pwd_hash(REPO_ID, PASSWORD, 2, "", ALGO_ARGON2ID, Some("2,102400,8")).unwrap();
        let implicit = derive_pwd_hash(REPO_ID, PASSWORD, 2, "", ALGO_ARGON2ID, None).unwrap();
        assert_eq!(explicit, implicit);
    }

    #[test]
    fn test_verify_pwd_hash() {
        for algo in [ALGO_PBKDF2_SHA256, ALGO_ARGON2ID] {
            let params = if algo == ALGO_PBKDF2_SHA256 {
                Some("2000")
            } else {
                Some("2,4096,1")
            };
            let hash = derive_pwd_hash(REPO_ID, PASSWORD, 2, "", algo, params).unwrap();
            assert!(verify_pwd_hash(
                REPO_ID, PASSWORD, 2, "", &hash, algo, params
            ));
            assert!(!verify_pwd_hash(
                REPO_ID, "wrong", 2, "", &hash, algo, params
            ));
            assert!(!verify_pwd_hash(
                "other-repo",
                PASSWORD,
                2,
                "",
                &hash,
                algo,
                params
            ));
            assert!(!verify_pwd_hash(
                REPO_ID, PASSWORD, 4, SALT_A, &hash, algo, params
            ));
        }
    }

    #[test]
    fn test_verify_pwd_hash_is_case_and_parameter_sensitive() {
        let hash = derive_pwd_hash(REPO_ID, PASSWORD, 2, "", ALGO_PBKDF2_SHA256, None).unwrap();
        assert!(!verify_pwd_hash(
            REPO_ID,
            PASSWORD,
            2,
            "",
            &hash.to_uppercase(),
            ALGO_PBKDF2_SHA256,
            None
        ));
        assert!(!verify_pwd_hash(
            REPO_ID,
            PASSWORD,
            2,
            "",
            &hash,
            ALGO_PBKDF2_SHA256,
            Some("2000")
        ));
    }

    /// Unsupported algorithms and out-of-range parameters fail closed.
    #[test]
    fn test_verify_pwd_hash_fails_closed() {
        let hash = derive_pwd_hash(REPO_ID, PASSWORD, 2, "", ALGO_PBKDF2_SHA256, None).unwrap();
        assert!(!verify_pwd_hash(
            REPO_ID, PASSWORD, 2, "", &hash, "scrypt", None
        ));
        assert!(!verify_pwd_hash(
            REPO_ID,
            PASSWORD,
            2,
            "",
            &hash,
            ALGO_ARGON2ID,
            Some("2,4294967295,8")
        ));
    }

    #[test]
    fn test_derive_pwd_hash_rejects_unknown_algo_and_bad_salt() {
        assert!(matches!(
            derive_pwd_hash(REPO_ID, PASSWORD, 2, "", "PBKDF2", None),
            Err(CryptoError::UnsupportedAlgo(_))
        ));
        assert!(matches!(
            derive_pwd_hash(REPO_ID, PASSWORD, 4, "not-hex", ALGO_PBKDF2_SHA256, None),
            Err(CryptoError::InvalidSalt(_))
        ));
    }
}
