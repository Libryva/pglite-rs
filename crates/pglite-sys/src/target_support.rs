pub(crate) fn supported_target(os: &str, arch: &str, target_env: &str, abi: &str) -> bool {
    matches!(
        (os, arch, target_env, abi),
        ("macos", "aarch64", _, _)
            | ("macos", "x86_64", _, _)
            | ("linux", "x86_64", "gnu", _)
            | ("linux", "aarch64", "gnu", _)
            | ("windows", "x86_64", "gnu", "")
    )
}

pub(crate) fn unsupported_target_message(
    os: &str,
    target_env: &str,
    abi: &str,
    target: &str,
) -> Option<String> {
    if os == "windows" && target_env == "msvc" {
        return Some(format!(
            "super-pglite-rs does not support Windows MSVC target `{target}`. \
             Use the supported Tier 1 GNU toolchain target `x86_64-pc-windows-gnu` \
             (`rustup target add x86_64-pc-windows-gnu`)."
        ));
    }
    if os == "windows" && target_env == "gnu" && abi == "llvm" {
        return Some(format!(
            "super-pglite-rs Tier 2 target `{target}` (gnullvm) is not verified for default builds. \
             Use `x86_64-pc-windows-gnu`, or set PGLITE_ALLOW_UNSUPPORTED_TARGET=1 with PGLITE_LIB_DIR for testing."
        ));
    }
    if os == "linux" && target_env == "musl" {
        return Some(format!(
            "super-pglite-rs does not support Linux musl target `{target}`. \
             Supported Linux targets are `x86_64-unknown-linux-gnu` and `aarch64-unknown-linux-gnu`."
        ));
    }
    None
}

pub(crate) fn generic_unsupported_target_message(target: &str) -> String {
    format!(
        "super-pglite-rs does not support target `{target}`. \
         Supported Tier 1 targets: aarch64-apple-darwin, x86_64-apple-darwin, \
         x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu, x86_64-pc-windows-gnu."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier1_targets_are_supported() {
        for (os, arch, env, abi) in [
            ("macos", "aarch64", "", ""),
            ("macos", "x86_64", "", ""),
            ("linux", "x86_64", "gnu", ""),
            ("linux", "aarch64", "gnu", ""),
            ("windows", "x86_64", "gnu", ""),
        ] {
            assert!(supported_target(os, arch, env, abi), "{os}-{arch}-{env}-{abi}");
        }
    }

    #[test]
    fn msvc_is_rejected_with_the_gnu_instruction() {
        assert!(!supported_target("windows", "x86_64", "msvc", ""));
        let message = unsupported_target_message(
            "windows",
            "msvc",
            "",
            "x86_64-pc-windows-msvc",
        )
        .expect("msvc must have an explicit message");
        assert!(message.contains("does not support Windows MSVC"));
        assert!(message.contains("x86_64-pc-windows-gnu"));
    }

    #[test]
    fn gnullvm_is_tier2_and_musl_is_rejected() {
        assert!(!supported_target("windows", "x86_64", "gnu", "llvm"));
        let gnullvm = unsupported_target_message(
            "windows",
            "gnu",
            "llvm",
            "x86_64-pc-windows-gnullvm",
        )
        .expect("gnullvm must have an explicit message");
        assert!(gnullvm.contains("Tier 2"));
        assert!(gnullvm.contains("PGLITE_ALLOW_UNSUPPORTED_TARGET=1"));

        assert!(!supported_target("linux", "x86_64", "musl", ""));
        let musl =
            unsupported_target_message("linux", "musl", "", "x86_64-unknown-linux-musl")
                .expect("musl must have an explicit message");
        assert!(musl.contains("Linux musl"));
        assert!(musl.contains("x86_64-unknown-linux-gnu"));
    }

    #[test]
    fn unknown_targets_fall_back_to_the_generic_message() {
        assert!(!supported_target("freebsd", "x86_64", "", ""));
        assert!(unsupported_target_message("freebsd", "", "", "x86_64-unknown-freebsd").is_none());
        let generic = generic_unsupported_target_message("x86_64-unknown-freebsd");
        assert!(generic.contains("Supported Tier 1 targets"));
        assert!(generic.contains("x86_64-pc-windows-gnu"));
    }

    #[test]
    fn armv7_windows_is_rejected() {
        assert!(!supported_target("windows", "x86", "gnu", ""));
              assert!(unsupported_target_message("windows", "gnu", "", "i686-pc-windows-gnu").is_none());
    }
}
