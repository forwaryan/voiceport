//! Startup discriminator shared by the App and its status client.
use std::ffi::OsString;

pub const FLAG: &str = "--acceptance-v1";

pub fn valid_run_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && id.bytes().any(|b| b != b'0')
}

pub fn parse(
    args: &[OsString],
    test_build: bool,
) -> Result<Option<(&str, &[OsString])>, &'static str> {
    let reserved = |arg: &OsString| arg.as_encoded_bytes().starts_with(b"--acceptance");
    if !args.first().is_some_and(reserved) {
        return Ok(None);
    }
    if cfg!(target_os = "macos")
        && !test_build
        && let [flag, id, rest @ ..] = args
        && flag == FLAG
        && let Some(id) = id.to_str().filter(|id| valid_run_id(id))
        && !rest.iter().any(reserved)
    {
        return Ok(Some((id, rest)));
    }
    Err("Invalid acceptance launch arguments or packaged identity.")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn acceptance_startup_is_explicit_and_versioned() {
        let check = |args: &[&str], test| {
            let args = args.iter().map(OsString::from).collect::<Vec<_>>();
            parse(&args, test)
                .map(|profile| profile.map(|(id, tail)| (id.to_owned(), tail.to_vec())))
        };
        assert_eq!(check(&["--apply-staged-update", "path"], false), Ok(None));
        assert_eq!(check(&["--show-window"], true), Ok(None));
        assert!(check(&[FLAG, RUN], true).is_err());
        assert!(check(&[FLAG], false).is_err());
        assert!(check(&[FLAG, ""], false).is_err());
        assert!(check(&[FLAG, "../../normal"], false).is_err());
        assert!(check(&["--acceptance-v2", RUN], false).is_err());
        for profile in [false, true] {
            assert_eq!(
                check(
                    &[
                        "sources",
                        "update",
                        "example",
                        "--name",
                        "--acceptance-notes"
                    ],
                    profile
                ),
                Ok(None)
            );
        }
        assert!(check(&[FLAG, RUN, FLAG, RUN], false).is_err());
        #[cfg(target_os = "macos")]
        assert_eq!(check(&[FLAG, RUN], false), Ok(Some((RUN.into(), vec![]))));
    }
}
