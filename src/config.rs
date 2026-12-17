use std::path::PathBuf;

pub fn default_path(file: &str) -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|path| path.join("kube-commander").join(file))
}

pub fn context_matches(pattern: &str, context: &str) -> bool {
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return pattern == context;
    };
    let Some(mut remaining) = context.strip_prefix(prefix) else {
        return false;
    };
    let mut parts = rest.split('*').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            return remaining.ends_with(part);
        }
        let Some(index) = remaining.find(part) else {
            return false;
        };
        remaining = &remaining[index + part.len()..];
    }
    false
}
