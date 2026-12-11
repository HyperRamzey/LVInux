//! The `--set NAME=VALUE` argument of `play`: the name must be a `LVINUX_`
//! switch, and never empty — `std::env::set_var("")` panics, which would kill
//! the launcher after it had already written its log.
//!
//! Its own module, like `logs`, so the check is compiled and tested where the
//! title's Windows-only crates are: `rustc --test apps/lvinux/src/switches.rs`.

pub(crate) fn switch_arg(text: &str) -> std::result::Result<String, String> {
    let Some((name, _)) = text.split_once('=') else {
        return Err("a switch is NAME=VALUE".to_owned());
    };
    let name = name.trim();
    if name.is_empty() || !name.starts_with("LVINUX_") {
        return Err(format!("{name:?} is not a switch name (LVINUX_...): --set NAME=VALUE"));
    }
    Ok(text.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::switch_arg;

    /// The `--set` argument cannot make an empty or non-switch environment
    /// variable: an empty name panics `set_var`.
    #[test]
    fn set_switches_are_named_lvinux_pairs() {
        assert_eq!(switch_arg("LVINUX_X=1").unwrap(), "LVINUX_X=1");
        assert_eq!(switch_arg("  LVINUX_X=1  ").unwrap(), "LVINUX_X=1", "trimmed like the name check");
        assert!(switch_arg("LVINUX_X=").is_ok());
        assert!(switch_arg("=1").is_err());
        assert!(switch_arg("PATH=/bin").is_err());
        assert!(switch_arg("LVINUX_X").is_err());
    }
}
