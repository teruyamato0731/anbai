//! Match supported ROS node selectors by complete namespace tokens.
use crate::valid_fqn;

pub(super) fn valid_selector(selector: &str) -> bool {
    selector.strip_prefix('/').is_some_and(|path| {
        path.split('/')
            .all(|part| matches!(part, "*" | "**") || valid_fqn(&format!("/{part}")))
    })
}

// '*' consumes one token; '**' consumes any number, including zero.
// Match only validated selectors and absolute concrete node names.
// Prefix propagation for '**' is linear in the length of the target.
pub(super) fn matches(selector: &str, target: &str) -> bool {
    if !valid_selector(selector) || !valid_fqn(target) {
        return false;
    }
    let parts: Vec<_> = target[1..].split('/').collect();
    let mut reachable = vec![false; parts.len() + 1];
    reachable[0] = true;
    for pattern in selector[1..].split('/') {
        if pattern == "**" {
            for i in 1..reachable.len() {
                reachable[i] |= reachable[i - 1];
            }
        } else {
            for i in (1..reachable.len()).rev() {
                reachable[i] = reachable[i - 1] && (pattern == "*" || pattern == parts[i - 1]);
            }
            reachable[0] = false;
        }
    }
    reachable[parts.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_tokens_only() {
        for (pattern, target, expected) in [
            ("/**", "/n", true),
            ("/**", "/robot/controller", true),
            ("/robot/*", "/robot/controller", true),
            ("/robot/*", "/robot/nested/controller", false),
            ("/robot/**", "/robot", true),
            ("/robot/**", "/robot/nested/controller", true),
            ("/**/controller", "/controller", true),
            ("/**/controller", "/robot/nested/controller", true),
            ("/**/controller", "/robot/controller2", false),
            ("/robot/**/controller", "/robot/controller", true),
            ("/robot/**/controller", "/robot/nested/controller", true),
            ("/**/**/n", "/n", true),
            ("/robot/*", "/robot", false),
            ("/robot/**", "/robots/controller", false),
        ] {
            assert_eq!(matches(pattern, target), expected, "{pattern} vs {target}");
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
            assert!(!matches(invalid, "/robot/controller"));
        }
        assert!(!matches("/**", "/robot/*"));
    }
}
