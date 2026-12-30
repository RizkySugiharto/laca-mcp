use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use url::Url;

/// Convert a local filesystem path to a standards-compliant `file://` URI.
/// On Windows, normalizes drive letters to lowercase (`file:///d:/...`) for broad LSP server compatibility.
pub fn path_to_file_uri(path: &Path) -> String {
    let canon = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Ok(url) = Url::from_file_path(&canon) {
        let s = url.to_string();
        #[cfg(windows)]
        {
            // Normalize `file:///D:/...` -> `file:///d:/...`
            if let Some(rest) = s.strip_prefix("file:///")
                && rest.len() >= 2
                && rest.as_bytes()[0].is_ascii_alphabetic()
                && rest.as_bytes()[1] == b':'
            {
                let mut chars = rest.chars();
                if let Some(drive) = chars.next() {
                    return format!("file:///{}{}", drive.to_ascii_lowercase(), chars.as_str());
                }
            }
        }
        return s;
    }
    let posix = canon.to_string_lossy().replace('\\', "/");
    if posix.starts_with('/') {
        format!("file://{posix}")
    } else {
        format!("file:///{posix}")
    }
}

/// Normalized case-insensitive key on Windows, exact canonical path on Unix.
pub fn normalized_path_key(path: &Path) -> String {
    let canon = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canon.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    {
        s.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        s
    }
}

/// Convert a `file://` URI back into a local `PathBuf`.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    if let Ok(url) = Url::parse(uri)
        && url.scheme() == "file"
        && let Ok(p) = url.to_file_path()
    {
        return Some(dunce::canonicalize(&p).unwrap_or(p));
    }
    let stripped = uri.strip_prefix("file://")?;
    let decoded = urlencoding::decode(stripped).ok()?.into_owned();
    #[cfg(windows)]
    let cleaned = if decoded.starts_with('/')
        && decoded.len() >= 3
        && decoded.as_bytes()[1].is_ascii_alphabetic()
        && decoded.as_bytes()[2] == b':'
    {
        &decoded[1..]
    } else {
        decoded.as_str()
    };
    #[cfg(not(windows))]
    let cleaned = decoded.as_str();
    Some(PathBuf::from(cleaned))
}

/// Format a `file://` URI for human/LLM display matching Claude Code's `formatUri`:
/// uses relative POSIX path from `base_dir` if shorter and not starting with `../../`, else full POSIX path.
pub fn format_uri(uri: &str, base_dir: &Path) -> String {
    let Some(path) = file_uri_to_path(uri) else {
        return uri.to_string();
    };
    let full_posix = path.to_string_lossy().replace('\\', "/");
    let base_canon = dunce::canonicalize(base_dir).unwrap_or_else(|_| base_dir.to_path_buf());
    if let Some(rel) = relative_posix(&path, &base_canon)
        && rel.len() < full_posix.len()
        && !rel.starts_with("../../")
    {
        return rel;
    }
    full_posix
}

fn relative_posix(target: &Path, base: &Path) -> Option<String> {
    #[cfg(windows)]
    {
        let t_str = target.to_string_lossy().replace('\\', "/");
        let b_str = base.to_string_lossy().replace('\\', "/");
        if t_str.len() >= 2
            && b_str.len() >= 2
            && t_str.as_bytes()[1] == b':'
            && b_str.as_bytes()[1] == b':'
            && !t_str.as_bytes()[0].eq_ignore_ascii_case(&b_str.as_bytes()[0])
        {
            return None;
        }
        let t_parts: Vec<&str> = t_str.split('/').filter(|s| !s.is_empty()).collect();
        let b_parts: Vec<&str> = b_str.split('/').filter(|s| !s.is_empty()).collect();
        let mut common = 0usize;
        while common < t_parts.len()
            && common < b_parts.len()
            && t_parts[common].eq_ignore_ascii_case(b_parts[common])
        {
            common += 1;
        }
        let mut rel: Vec<&str> = vec![".."; b_parts.len().saturating_sub(common)];
        for p in &t_parts[common..] {
            rel.push(*p);
        }
        if rel.is_empty() {
            Some(".".to_string())
        } else {
            Some(rel.join("/"))
        }
    }
    #[cfg(not(windows))]
    {
        let t_parts: Vec<&str> = target
            .to_str()?
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        let b_parts: Vec<&str> = base
            .to_str()?
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        let mut common = 0usize;
        while common < t_parts.len() && common < b_parts.len() && t_parts[common] == b_parts[common]
        {
            common += 1;
        }
        let mut rel: Vec<&str> = vec![".."; b_parts.len().saturating_sub(common)];
        for p in &t_parts[common..] {
            rel.push(*p);
        }
        if rel.is_empty() {
            Some(".".to_string())
        } else {
            Some(rel.join("/"))
        }
    }
}

/// Filter out `.gitignore`-matched file URIs via `git check-ignore --stdin` (in batches of 50,
/// matching Claude Code CLI behavior). Fails open if `git` is unavailable or `base_dir` is not a repo.
pub async fn filter_gitignored_uris(uris: &[String], base_dir: &Path) -> HashSet<String> {
    let mut ignored = HashSet::new();
    if uris.is_empty() {
        return ignored;
    }
    let unique: Vec<String> = uris
        .iter()
        .cloned()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    for chunk in unique.chunks(50) {
        let mut path_to_uri: Vec<(String, String)> = Vec::new();
        for uri in chunk {
            if let Some(p) = file_uri_to_path(uri) {
                path_to_uri.push((p.to_string_lossy().replace('\\', "/"), uri.clone()));
            }
        }
        if path_to_uri.is_empty() {
            continue;
        }
        let stdin_data = path_to_uri
            .iter()
            .map(|(p, _)| p.as_str())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";

        let mut cmd = tokio::process::Command::new("git");
        cmd.args(["check-ignore", "--stdin"])
            .current_dir(base_dir)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            cmd.creation_flags(0x0800_0000);
        }

        let Ok(mut child) = cmd.spawn() else {
            return ignored;
        };
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(stdin_data.as_bytes()).await;
            drop(stdin);
        }
        let Ok(Ok(output)) =
            tokio::time::timeout(std::time::Duration::from_secs(5), child.wait_with_output()).await
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let ignored_paths: HashSet<String> = stdout
            .lines()
            .map(|l| l.trim().replace('\\', "/").to_ascii_lowercase())
            .filter(|l| !l.is_empty())
            .collect();
        for (p, uri) in path_to_uri {
            if ignored_paths.contains(&p.to_ascii_lowercase()) {
                ignored.insert(uri);
            }
        }
    }
    ignored
}

/// Map LSP `SymbolKind` integer (1..=26) to human-readable name.
pub fn symbol_kind_name(kind: u64) -> &'static str {
    match kind {
        1 => "File",
        2 => "Module",
        3 => "Namespace",
        4 => "Package",
        5 => "Class",
        6 => "Method",
        7 => "Property",
        8 => "Field",
        9 => "Constructor",
        10 => "Enum",
        11 => "Interface",
        12 => "Function",
        13 => "Variable",
        14 => "Constant",
        15 => "String",
        16 => "Number",
        17 => "Boolean",
        18 => "Array",
        19 => "Object",
        20 => "Key",
        21 => "Null",
        22 => "EnumMember",
        23 => "Struct",
        24 => "Event",
        25 => "Operator",
        26 => "TypeParameter",
        _ => "Unknown",
    }
}

pub fn diagnostic_severity_name(sev: u64) -> &'static str {
    match sev {
        1 => "Error",
        2 => "Warning",
        3 => "Info",
        4 => "Hint",
        _ => "Info",
    }
}

/// Extract `(uri, 1-based line, 1-based character)` from either a `Location` or a `LocationLink`.
fn extract_location(val: &Value) -> Option<(String, u64, u64)> {
    // LocationLink: { targetUri, targetSelectionRange, targetRange }
    if let Some(uri) = val.get("targetUri").and_then(|v| v.as_str()) {
        let range = val
            .get("targetSelectionRange")
            .or_else(|| val.get("targetRange"))?;
        let start = range.get("start")?;
        let line = start.get("line")?.as_u64()? + 1;
        let ch = start.get("character")?.as_u64()? + 1;
        return Some((uri.to_string(), line, ch));
    }
    // Location: { uri, range }
    let uri = val.get("uri").and_then(|v| v.as_str())?;
    let start = val.get("range")?.get("start")?;
    let line = start.get("line")?.as_u64()? + 1;
    let ch = start.get("character")?.as_u64()? + 1;
    Some((uri.to_string(), line, ch))
}

fn collect_locations(val: &Value) -> Vec<(String, u64, u64)> {
    match val {
        Value::Null => Vec::new(),
        Value::Array(arr) => arr.iter().filter_map(extract_location).collect(),
        Value::Object(_) => extract_location(val).into_iter().collect(),
        _ => Vec::new(),
    }
}

pub async fn format_definition_result(val: &Value, base_dir: &Path, is_impl: bool) -> String {
    let raw = collect_locations(val);
    let uris: Vec<String> = raw.iter().map(|(u, _, _)| u.clone()).collect();
    let ignored = filter_gitignored_uris(&uris, base_dir).await;
    let locs: Vec<_> = raw
        .into_iter()
        .filter(|(u, _, _)| !ignored.contains(u))
        .collect();

    if locs.is_empty() {
        return if is_impl {
            "No implementation found. This may occur if the cursor is not on an interface/trait/abstract symbol, or if the LSP server has not fully indexed the workspace.".to_string()
        } else {
            "No definition found. This may occur if the cursor is not on a symbol, or if the definition is in an external library not indexed by the LSP server.".to_string()
        };
    }

    if locs.len() == 1 {
        let (uri, line, ch) = &locs[0];
        let p = format_uri(uri, base_dir);
        return if is_impl {
            format!("Implemented in {p}:{line}:{ch}")
        } else {
            format!("Defined in {p}:{line}:{ch}")
        };
    }

    let label = if is_impl { "implementations" } else { "definitions" };
    let mut out = format!("Found {} {label}:\n", locs.len());
    for (uri, line, ch) in locs {
        out.push_str(&format!("  {}:{line}:{ch}\n", format_uri(&uri, base_dir)));
    }
    out.trim_end().to_string()
}

pub async fn format_references_result(val: &Value, base_dir: &Path) -> String {
    let raw = collect_locations(val);
    let uris: Vec<String> = raw.iter().map(|(u, _, _)| u.clone()).collect();
    let ignored = filter_gitignored_uris(&uris, base_dir).await;
    let locs: Vec<_> = raw
        .into_iter()
        .filter(|(u, _, _)| !ignored.contains(u))
        .collect();

    if locs.is_empty() {
        return "No references found. This may occur if the symbol has no usages, or if the LSP server has not fully indexed the workspace.".to_string();
    }
    if locs.len() == 1 {
        let (uri, line, ch) = &locs[0];
        return format!("Found 1 reference:\n  {}:{line}:{ch}", format_uri(uri, base_dir));
    }

    let mut by_file: BTreeMap<String, Vec<(u64, u64)>> = BTreeMap::new();
    for (uri, line, ch) in &locs {
        by_file
            .entry(format_uri(uri, base_dir))
            .or_default()
            .push((*line, *ch));
    }

    let mut out = format!(
        "Found {} references across {} files:\n",
        locs.len(),
        by_file.len()
    );
    for (file, mut positions) in by_file {
        positions.sort();
        positions.dedup();
        out.push_str(&format!("\n{file}:\n"));
        for (line, ch) in positions {
            out.push_str(&format!("  Line {line}:{ch}\n"));
        }
    }
    out.trim_end().to_string()
}

fn extract_hover_contents(contents: &Value) -> String {
    match contents {
        Value::String(s) => s.trim().to_string(),
        Value::Object(map) => {
            if let Some(v) = map.get("value").and_then(|v| v.as_str()) {
                if let Some(lang) = map.get("language").and_then(|v| v.as_str()) {
                    format!("```{lang}\n{}\n```", v.trim())
                } else {
                    v.trim().to_string()
                }
            } else {
                String::new()
            }
        }
        Value::Array(arr) => arr
            .iter()
            .map(extract_hover_contents)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n"),
        _ => String::new(),
    }
}

pub fn format_hover_result(val: &Value) -> String {
    if val.is_null() {
        return "No hover information available. This may occur if the cursor is not on a symbol, or if the LSP server has not fully indexed the file.".to_string();
    }
    let text = val
        .get("contents")
        .map(extract_hover_contents)
        .unwrap_or_default();
    if text.is_empty() {
        return "No hover information available. This may occur if the cursor is not on a symbol, or if the LSP server has not fully indexed the file.".to_string();
    }
    if let Some(start) = val.get("range").and_then(|r| r.get("start"))
        && let (Some(line), Some(ch)) = (
            start.get("line").and_then(|v| v.as_u64()),
            start.get("character").and_then(|v| v.as_u64()),
        )
    {
        return format!("Hover info at {}:{}:\n\n{text}", line + 1, ch + 1);
    }
    text
}

fn append_document_symbols(symbols: &[Value], indent: usize, out: &mut String) {
    let prefix = "  ".repeat(indent);
    for sym in symbols {
        let name = sym.get("name").and_then(|v| v.as_str()).unwrap_or("<unnamed>");
        let kind = sym
            .get("kind")
            .and_then(|v| v.as_u64())
            .map(symbol_kind_name)
            .unwrap_or("Unknown");
        let detail = sym
            .get("detail")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let line = sym
            .get("selectionRange")
            .or_else(|| sym.get("range"))
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("line"))
            .and_then(|v| v.as_u64())
            .map(|l| l + 1);

        out.push_str(&format!("{prefix}{name} ({kind})"));
        if let Some(d) = detail {
            out.push_str(&format!(" [{d}]"));
        }
        if let Some(l) = line {
            out.push_str(&format!(" - Line {l}"));
        }
        out.push('\n');

        if let Some(children) = sym.get("children").and_then(|v| v.as_array())
            && !children.is_empty()
        {
            append_document_symbols(children, indent + 1, out);
        }
    }
}

pub async fn format_document_symbol_result(val: &Value, base_dir: &Path) -> String {
    let Some(arr) = val.as_array() else {
        return "No symbols found in document. This may occur if the file is empty, not supported by the LSP server, or if the server has not fully indexed the file.".to_string();
    };
    if arr.is_empty() {
        return "No symbols found in document. This may occur if the file is empty, not supported by the LSP server, or if the server has not fully indexed the file.".to_string();
    }
    // Flat SymbolInformation[] carries `location` directly
    if arr[0].get("location").is_some() {
        return format_workspace_symbol_result(val, base_dir).await;
    }
    let mut out = String::from("Document symbols:\n");
    append_document_symbols(arr, 0, &mut out);
    out.trim_end().to_string()
}

pub async fn format_workspace_symbol_result(val: &Value, base_dir: &Path) -> String {
    let Some(arr) = val.as_array() else {
        return "No symbols found in workspace. This may occur if the workspace is empty, or if the LSP server has not finished indexing the project.".to_string();
    };
    if arr.is_empty() {
        return "No symbols found in workspace. This may occur if the workspace is empty, or if the LSP server has not finished indexing the project.".to_string();
    }

    let uris: Vec<String> = arr
        .iter()
        .filter_map(|s| s.get("location")?.get("uri")?.as_str().map(String::from))
        .collect();
    let ignored = filter_gitignored_uris(&uris, base_dir).await;

    let mut by_file: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut total = 0usize;
    for sym in arr {
        let Some(loc) = sym.get("location") else {
            continue;
        };
        let Some(uri) = loc.get("uri").and_then(|v| v.as_str()) else {
            continue;
        };
        if ignored.contains(uri) {
            continue;
        }
        let name = sym.get("name").and_then(|v| v.as_str()).unwrap_or("<unnamed>");
        let kind = sym
            .get("kind")
            .and_then(|v| v.as_u64())
            .map(symbol_kind_name)
            .unwrap_or("Unknown");
        let line = loc
            .get("range")
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("line"))
            .and_then(|v| v.as_u64())
            .map(|l| l + 1)
            .unwrap_or(1);
        let container = sym
            .get("containerName")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let line_str = match container {
            Some(c) => format!("  {name} ({kind}) - Line {line} in {c}"),
            None => format!("  {name} ({kind}) - Line {line}"),
        };
        by_file
            .entry(format_uri(uri, base_dir))
            .or_default()
            .push(line_str);
        total += 1;
    }

    if total == 0 {
        return "No symbols found in workspace. This may occur if the workspace is empty, or if the LSP server has not finished indexing the project.".to_string();
    }

    let mut out = format!("Found {total} symbol(s) in workspace:\n");
    for (file, lines) in by_file {
        out.push_str(&format!("\n{file}:\n"));
        for l in lines {
            out.push_str(&l);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

pub fn format_call_hierarchy_prepare(val: &Value, base_dir: &Path) -> String {
    let Some(arr) = val.as_array() else {
        return "No call hierarchy item found at this position".to_string();
    };
    if arr.is_empty() {
        return "No call hierarchy item found at this position".to_string();
    }
    let fmt_item = |item: &Value| -> String {
        let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("<unnamed>");
        let kind = item
            .get("kind")
            .and_then(|v| v.as_u64())
            .map(symbol_kind_name)
            .unwrap_or("Unknown");
        let uri = item.get("uri").and_then(|v| v.as_str()).unwrap_or("");
        let path = format_uri(uri, base_dir);
        let line = item
            .get("selectionRange")
            .or_else(|| item.get("range"))
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("line"))
            .and_then(|v| v.as_u64())
            .map(|l| l + 1)
            .unwrap_or(1);
        let detail = item
            .get("detail")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        match detail {
            Some(d) => format!("{name} ({kind}) - {path}:{line} [{d}]"),
            None => format!("{name} ({kind}) - {path}:{line}"),
        }
    };
    if arr.len() == 1 {
        return format!("Call hierarchy item: {}", fmt_item(&arr[0]));
    }
    let mut out = format!("Found {} call hierarchy items:\n", arr.len());
    for item in arr {
        out.push_str(&format!("  {}\n", fmt_item(item)));
    }
    out.trim_end().to_string()
}

pub fn format_incoming_calls(val: &Value, base_dir: &Path) -> String {
    let Some(arr) = val.as_array() else {
        return "No incoming calls found (nothing calls this function)".to_string();
    };
    if arr.is_empty() {
        return "No incoming calls found (nothing calls this function)".to_string();
    }
    let mut by_file: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for call in arr {
        let Some(from) = call.get("from") else {
            continue;
        };
        let uri = from.get("uri").and_then(|v| v.as_str()).unwrap_or("");
        let name = from.get("name").and_then(|v| v.as_str()).unwrap_or("<unnamed>");
        let kind = from
            .get("kind")
            .and_then(|v| v.as_u64())
            .map(symbol_kind_name)
            .unwrap_or("Unknown");
        let line = from
            .get("selectionRange")
            .or_else(|| from.get("range"))
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("line"))
            .and_then(|v| v.as_u64())
            .map(|l| l + 1)
            .unwrap_or(1);
        let call_sites: Vec<String> = call
            .get("fromRanges")
            .and_then(|v| v.as_array())
            .map(|ranges| {
                ranges
                    .iter()
                    .filter_map(|r| {
                        let s = r.get("start")?;
                        Some(format!(
                            "{}:{}",
                            s.get("line")?.as_u64()? + 1,
                            s.get("character")?.as_u64()? + 1
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let entry = if call_sites.is_empty() {
            format!("  {name} ({kind}) - Line {line}")
        } else {
            format!(
                "  {name} ({kind}) - Line {line} [calls at: {}]",
                call_sites.join(", ")
            )
        };
        by_file
            .entry(format_uri(uri, base_dir))
            .or_default()
            .push(entry);
    }

    let mut out = format!("Found {} incoming call(s):\n", arr.len());
    for (file, entries) in by_file {
        out.push_str(&format!("\n{file}:\n"));
        for e in entries {
            out.push_str(&e);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

pub fn format_outgoing_calls(val: &Value, base_dir: &Path) -> String {
    let Some(arr) = val.as_array() else {
        return "No outgoing calls found (this function calls nothing)".to_string();
    };
    if arr.is_empty() {
        return "No outgoing calls found (this function calls nothing)".to_string();
    }
    let mut by_file: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for call in arr {
        let Some(to) = call.get("to") else {
            continue;
        };
        let uri = to.get("uri").and_then(|v| v.as_str()).unwrap_or("");
        let name = to.get("name").and_then(|v| v.as_str()).unwrap_or("<unnamed>");
        let kind = to
            .get("kind")
            .and_then(|v| v.as_u64())
            .map(symbol_kind_name)
            .unwrap_or("Unknown");
        let line = to
            .get("selectionRange")
            .or_else(|| to.get("range"))
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("line"))
            .and_then(|v| v.as_u64())
            .map(|l| l + 1)
            .unwrap_or(1);
        let call_sites: Vec<String> = call
            .get("fromRanges")
            .and_then(|v| v.as_array())
            .map(|ranges| {
                ranges
                    .iter()
                    .filter_map(|r| {
                        let s = r.get("start")?;
                        Some(format!(
                            "{}:{}",
                            s.get("line")?.as_u64()? + 1,
                            s.get("character")?.as_u64()? + 1
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let entry = if call_sites.is_empty() {
            format!("  {name} ({kind}) - Line {line}")
        } else {
            format!(
                "  {name} ({kind}) - Line {line} [called from: {}]",
                call_sites.join(", ")
            )
        };
        by_file
            .entry(format_uri(uri, base_dir))
            .or_default()
            .push(entry);
    }

    let mut out = format!("Found {} outgoing call(s):\n", arr.len());
    for (file, entries) in by_file {
        out.push_str(&format!("\n{file}:\n"));
        for e in entries {
            out.push_str(&e);
            out.push('\n');
        }
    }
    out.trim_end().to_string()
}

/// Format cached `textDocument/publishDiagnostics` entries for a file.
pub fn format_diagnostics(uri: &str, diagnostics: &[Value], base_dir: &Path) -> String {
    let display_path = format_uri(uri, base_dir);
    if diagnostics.is_empty() {
        return format!("No diagnostics reported for {display_path}.");
    }
    let mut items: Vec<(u64, u64, u64, String)> = diagnostics
        .iter()
        .map(|d| {
            let sev = d.get("severity").and_then(|v| v.as_u64()).unwrap_or(3);
            let start = d.get("range").and_then(|r| r.get("start"));
            let line = start
                .and_then(|s| s.get("line"))
                .and_then(|v| v.as_u64())
                .map(|l| l + 1)
                .unwrap_or(1);
            let ch = start
                .and_then(|s| s.get("character"))
                .and_then(|v| v.as_u64())
                .map(|c| c + 1)
                .unwrap_or(1);
            let source = d
                .get("source")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let code = match d.get("code") {
                Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
                Some(Value::Number(n)) => Some(n.to_string()),
                _ => None,
            };
            let msg = d
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let tag = match (source, code) {
                (Some(s), Some(c)) => format!(" [{s} {c}]"),
                (Some(s), None) => format!(" [{s}]"),
                (None, Some(c)) => format!(" [{c}]"),
                (None, None) => String::new(),
            };
            let formatted = format!(
                "  [{}] Line {line}:{ch}{tag}: {msg}",
                diagnostic_severity_name(sev)
            );
            (sev, line, ch, formatted)
        })
        .collect();
    items.sort_by_key(|(sev, line, ch, _)| (*sev, *line, *ch));

    let total = items.len();
    let shown = total.min(50);
    let mut out = format!("Found {total} diagnostic(s) in {display_path}:\n");
    for (_, _, _, line) in items.into_iter().take(shown) {
        out.push_str(&line);
        out.push('\n');
    }
    if total > shown {
        out.push_str(&format!("  ... ({} more diagnostics omitted)\n", total - shown));
    }
    out.trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hover_formats_markdown_and_range() {
        let v = json!({
            "contents": { "kind": "markdown", "value": "```rust\nfn main()\n```" },
            "range": { "start": { "line": 9, "character": 3 }, "end": { "line": 9, "character": 7 } }
        });
        let out = format_hover_result(&v);
        assert!(out.contains("Hover info at 10:4:"));
        assert!(out.contains("fn main()"));
    }

    #[test]
    fn diagnostics_sorts_errors_before_warnings() {
        let diags = vec![
            json!({ "severity": 2, "range": { "start": { "line": 1, "character": 0 } }, "source": "rustc", "code": "dead_code", "message": "unused fn" }),
            json!({ "severity": 1, "range": { "start": { "line": 4, "character": 2 } }, "source": "rustc", "code": "E0425", "message": "cannot find value `x`" }),
        ];
        let out = format_diagnostics("file:///tmp/demo.rs", &diags, Path::new("/tmp"));
        let err_pos = out.find("[Error]").unwrap();
        let warn_pos = out.find("[Warning]").unwrap();
        assert!(err_pos < warn_pos);
        assert!(out.contains("Line 5:3 [rustc E0425]"));
    }
}
