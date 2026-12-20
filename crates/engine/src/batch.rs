//! Dynamic template configuration and batch document generation.
//!
//! A batch job pairs a base `.docx` template (containing `{{placeholder}}` markers, styles,
//! margins, headers/footers) with an optional [`TemplateConfig`] JSON file and one or more JSON
//! data records, producing `.docx`, `.pdf`, and/or `.png` files for each record.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{Region, Session, io};

/// A single engine command executed on the template before filling placeholders.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct TemplateCommand {
    /// Engine command id (for example `page.margins`, `font.name`, `font.size`).
    pub command: String,
    /// Optional JSON parameters passed to [`Session::run`].
    pub params: Value,
}

/// Maps a JSON data path to a template placeholder such as `{{judul}}`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct FieldMapping {
    /// Placeholder text in the `.docx` template (for example `{{judul}}`).
    pub placeholder: String,
    /// Dot-separated path in each JSON record (for example `identitas.judul` or `daftar_pustaka`).
    pub source: String,
    /// Formatting mode for arrays/objects: `plain` (default), `lines`, `numbered`, or `bullets`.
    pub mode: Option<String>,
    /// Optional prefix prepended when the resolved value is non-empty.
    pub prefix: Option<String>,
}

/// Companion configuration for a dynamic `.docx` template.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct TemplateConfig {
    /// Optional path to the base `.docx` template.
    pub template_path: Option<String>,
    /// Human-readable description of this template (shown in UI / AI chat).
    pub description: Option<String>,
    /// Output filename stem pattern using `{index}` or `{field}` tokens (default: `doc_{index}`).
    pub output_pattern: String,
    /// Default output formats: `docx`, `pdf`, `png`.
    pub formats: Vec<String>,
    /// Engine commands applied to the template before replacing placeholders.
    pub style_commands: Vec<TemplateCommand>,
    /// Explicit placeholder-to-JSON mappings. Unmapped top-level keys also match `{{key}}`.
    pub mappings: Vec<FieldMapping>,
}

/// Parameters for executing a batch generation run.
#[derive(Clone, Debug)]
pub struct BatchJob {
    pub template_docx: PathBuf,
    pub config: Option<TemplateConfig>,
    pub records: Vec<Value>,
    pub output_dir: PathBuf,
    pub formats: Vec<String>,
    pub png_page: u32,
    pub png_scale: f32,
}

/// Result for a single generated document in a batch.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchItemResult {
    pub index: usize,
    pub name: String,
    pub outputs: Vec<PathBuf>,
    pub error: Option<String>,
}

/// Summary of a completed batch generation run.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchReport {
    pub total: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub items: Vec<BatchItemResult>,
}

/// Load JSON records from either a `.json` file (object or array) or a directory of `.json` files.
pub fn load_records_from_path(path: &Path) -> Result<Vec<Value>, String> {
    if path.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(path)
            .map_err(|e| format!("failed to read directory {}: {e}", path.display()))?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("json")))
            .collect();
        files.sort();
        let mut records = Vec::new();
        for file in files {
            records.extend(load_records_from_file(&file)?);
        }
        return Ok(records);
    }
    load_records_from_file(path)
}

fn load_records_from_file(path: &Path) -> Result<Vec<Value>, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let parsed: Value = serde_json::from_str(&raw).map_err(|e| format!("invalid JSON in {}: {e}", path.display()))?;
    match parsed {
        Value::Array(items) => Ok(items),
        other @ Value::Object(_) => Ok(vec![other]),
        _ => Err(format!("{}: expected a JSON object or array of objects", path.display())),
    }
}

/// Load a [`TemplateConfig`] from a `.json` file.
pub fn load_template_config(path: &Path) -> Result<TemplateConfig, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("failed to read config {}: {e}", path.display()))?;
    serde_json::from_str(&raw).map_err(|e| format!("invalid template config {}: {e}", path.display()))
}

/// Scan a document's plain text for `{{...}}` placeholders, returning unique sorted markers.
pub fn extract_placeholders(doc: &wordcraft_doc::Document) -> Vec<String> {
    let Ok(bytes) = io::save_bytes("inspect.txt", doc) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut found = BTreeSet::new();
    let mut rest = text.as_ref();
    while let Some(start) = rest.find("{{") {
        let after_open = &rest[start + 2..];
        let Some(end) = after_open.find("}}") else {
            break;
        };
        let inner = after_open[..end].trim();
        if !inner.is_empty() && !inner.contains('\n') && !inner.contains('\r') {
            found.insert(format!("{{{{{inner}}}}}"));
        }
        rest = &after_open[end + 2..];
    }
    found.into_iter().collect()
}

/// Execute a batch generation job, writing `.docx`, `.pdf`, and/or `.png` files to `job.output_dir`.
pub fn run_batch(job: &BatchJob) -> Result<BatchReport, String> {
    if job.records.is_empty() {
        return Err("no data records provided for batch generation".into());
    }
    std::fs::create_dir_all(&job.output_dir).map_err(|e| format!("failed to create output directory {}: {e}", job.output_dir.display()))?;

    let formats = resolve_formats(job);
    let mut items = Vec::with_capacity(job.records.len());
    let mut succeeded = 0usize;
    let mut failed = 0usize;

    for (idx, record) in job.records.iter().enumerate() {
        let stem = resolve_output_stem(job.config.as_ref(), record, idx + 1);
        match generate_one(job, record, &stem, &formats) {
            Ok(outputs) => {
                succeeded += 1;
                items.push(BatchItemResult { index: idx + 1, name: stem, outputs, error: None });
            }
            Err(err) => {
                failed += 1;
                items.push(BatchItemResult { index: idx + 1, name: stem, outputs: Vec::new(), error: Some(err) });
            }
        }
    }

    Ok(BatchReport { total: job.records.len(), succeeded, failed, items })
}

fn resolve_formats(job: &BatchJob) -> Vec<String> {
    let raw = if !job.formats.is_empty() {
        &job.formats
    } else if let Some(cfg) = &job.config
        && !cfg.formats.is_empty()
    {
        &cfg.formats
    } else {
        return vec!["docx".to_string()];
    };
    raw.iter().map(|f| f.trim().trim_start_matches('.').to_ascii_lowercase()).filter(|f| !f.is_empty()).collect()
}

fn generate_one(job: &BatchJob, record: &Value, stem: &str, formats: &[String]) -> Result<Vec<PathBuf>, String> {
    let region = Region::default();
    let (doc, _) = io::open_path_in(&job.template_docx, None, &region).map_err(|e| format!("open template: {e}"))?;
    let mut session = Session::new(doc);
    session.system_region = region;

    if let Some(cfg) = &job.config {
        apply_style_commands(&mut session, &cfg.style_commands)?;
        apply_explicit_mappings(&mut session, record, &cfg.mappings)?;
    }
    apply_auto_placeholders(&mut session, record, "")?;

    let mut outputs = Vec::new();
    for ext in formats {
        let out_path = job.output_dir.join(format!("{stem}.{ext}"));
        let out_str = out_path.to_str().ok_or_else(|| format!("non-UTF8 output path: {}", out_path.display()))?;
        if ext == "png" {
            session
                .run(
                    "file.exportPng",
                    &json!({"path": out_str, "page": job.png_page.max(1), "scale": job.png_scale.max(0.5)}),
                )
                .map_err(|e| format!("export png: {e}"))?;
        } else {
            let options = io::ExportOptions::default();
            let bytes = io::save_bytes_opts(out_str, &session.doc, &options).map_err(|e| format!("save {ext}: {e}"))?;
            std::fs::write(&out_path, bytes).map_err(|e| format!("write {}: {e}", out_path.display()))?;
        }
        outputs.push(out_path);
    }
    Ok(outputs)
}

fn apply_style_commands(session: &mut Session, commands: &[TemplateCommand]) -> Result<(), String> {
    for cmd in commands {
        let params = if cmd.params.is_null() { json!({}) } else { cmd.params.clone() };
        session.run(&cmd.command, &params).map_err(|e| format!("command `{}` failed: {e}", cmd.command))?;
    }
    Ok(())
}

fn apply_explicit_mappings(session: &mut Session, record: &Value, mappings: &[FieldMapping]) -> Result<(), String> {
    for mapping in mappings {
        let Some(val) = lookup_path(record, &mapping.source) else {
            continue;
        };
        let mut rendered = format_value(val, mapping.mode.as_deref());
        if let Some(prefix) = &mapping.prefix
            && !rendered.is_empty()
        {
            rendered = format!("{prefix}{rendered}");
        }
        replace_placeholder(session, &mapping.placeholder, &rendered)?;
    }
    Ok(())
}

fn apply_auto_placeholders(session: &mut Session, value: &Value, prefix: &str) -> Result<(), String> {
    let Some(map) = value.as_object() else {
        return Ok(());
    };
    for (key, val) in map {
        let full_key = if prefix.is_empty() { key.clone() } else { format!("{prefix}.{key}") };
        if val.is_object() {
            apply_auto_placeholders(session, val, &full_key)?;
        } else {
            let placeholder = format!("{{{{{full_key}}}}}");
            let rendered = format_value(val, None);
            replace_placeholder(session, &placeholder, &rendered)?;
        }
    }
    Ok(())
}

fn replace_placeholder(session: &mut Session, placeholder: &str, replacement: &str) -> Result<(), String> {
    // WordCraft's `edit.replaceAll` splits paragraphs on `\r`.
    let normalized = replacement.replace("\r\n", "\r").replace('\n', "\r");
    session
        .run("edit.replaceAll", &json!({"text": placeholder, "with": normalized}))
        .map_err(|e| format!("replace `{placeholder}`: {e}"))?;
    Ok(())
}

fn lookup_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for part in path.split('.') {
        cur = cur.get(part)?;
    }
    Some(cur)
}

fn format_value(value: &Value, mode: Option<&str>) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(|item| format_value(item, None)).filter(|s| !s.is_empty()).collect();
            match mode.unwrap_or("lines") {
                "numbered" => parts.iter().enumerate().map(|(i, s)| format!("{}. {s}", i + 1)).collect::<Vec<_>>().join("\r"),
                "bullets" => parts.iter().map(|s| format!("• {s}")).collect::<Vec<_>>().join("\r"),
                "plain" => parts.join(", "),
                _ => parts.join("\r"),
            }
        }
        Value::Object(map) => {
            map.iter().map(|(k, v)| format!("{k}: {}", format_value(v, None))).collect::<Vec<_>>().join("\r")
        }
    }
}

fn resolve_output_stem(config: Option<&TemplateConfig>, record: &Value, index: usize) -> String {
    let pattern = config.map(|c| c.output_pattern.trim()).filter(|p| !p.is_empty()).unwrap_or("doc_{index}");
    let mut out = pattern.replace("{index}", &format!("{index:02}"));
    if let Some(map) = record.as_object() {
        for (k, v) in map {
            let token = format!("{{{k}}}");
            if out.contains(&token) {
                let val = format_value(v, Some("plain"));
                out = out.replace(&token, &sanitize_filename(&val));
            }
        }
    }
    let sanitized = sanitize_filename(&out);
    if sanitized.is_empty() { format!("doc_{index:02}") } else { sanitized }
}

fn sanitize_filename(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ' ' { c } else { '_' })
        .collect();
    cleaned.trim().trim_matches('.').chars().take(80).collect()
}
