//! Validate the supported ROS node-selector syntax without resolving matches.
use crate::valid_fqn;

pub(super) fn valid_selector(selector: &str) -> bool {
    selector.strip_prefix('/').is_some_and(|path| {
        path.split('/')
            .all(|part| matches!(part, "*" | "**") || valid_fqn(&format!("/{part}")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_tokens_only() {
        for valid in ["/n", "/**", "/robot/*", "/robot/**", "/**/n", "/**/**/n"] {
            assert!(valid_selector(valid), "{valid}");
        }
        for invalid in [
            "**",
            "/",
            "/robot/",
            "/robot//controller",
            "/robot/n*",
            "/***",
            "/x?",
            "/x[1]",
        ] {
            assert!(!valid_selector(invalid), "{invalid}");
        }
    }
}
