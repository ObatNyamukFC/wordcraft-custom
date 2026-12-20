//! AI Chat (LM Studio) & Dynamic Batch Document Generator task pane.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use egui::Ui;
use serde_json::{Value, json};
use wordcraft_engine::batch::{BatchJob, BatchReport, TemplateConfig};

use crate::WordApp;

/// Operating mode for the AI assistant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AssistantMode {
    /// Helps design `.docx` templates, `{{placeholders}}`, styles, and JSON data mappings.
    #[default]
    TemplateMapping,
    /// Can directly execute WordCraft commands on the active document and trigger batch runs.
    FullAgentic,
}

/// A single chat message in the AI pane.
#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub role: &'static str,
    pub content: String,
    pub actions: Vec<Value>,
    pub applied: bool,
}

/// Persistent app-wide state for the AI Chat & Batch Generator pane.
pub struct AssistantState {
    pub open: bool,
    pub mode: AssistantMode,
    pub auto_apply_agentic: bool,
    pub lm_studio_url: String,
    pub model_name: String,
    pub messages: Vec<ChatMessage>,
    pub input_draft: String,
    pub pending_reply: Option<Receiver<Result<String, String>>>,
    pub template_path: String,
    pub config_path: String,
    pub data_path: String,
    pub output_dir: String,
    pub export_docx: bool,
    pub export_pdf: bool,
    pub export_png: bool,
    pub detected_placeholders: Vec<String>,
    pub batch_status: Option<String>,
    pub pending_batch: Option<Receiver<Result<BatchReport, String>>>,
}

impl Default for AssistantState {
    fn default() -> Self {
        Self {
            open: false,
            mode: AssistantMode::TemplateMapping,
            auto_apply_agentic: true,
            lm_studio_url: "http://127.0.0.1:1234/v1/chat/completions".to_string(),
            model_name: "local-model".to_string(),
            messages: vec![ChatMessage {
                role: "assistant",
                content: "Halo! Hubungkan ke LM Studio (default: http://127.0.0.1:1234). Pilih mode Template & Mapping untuk merancang template, atau Full Agentic untuk mengedit dokumen & menjalankan batch otomatis.".to_string(),
                actions: Vec::new(),
                applied: true,
            }],
            input_draft: String::new(),
            pending_reply: None,
            template_path: String::new(),
            config_path: String::new(),
            data_path: String::new(),
            output_dir: "output_batch".to_string(),
            export_docx: true,
            export_pdf: true,
            export_png: false,
            detected_placeholders: Vec::new(),
            batch_status: None,
            pending_batch: None,
        }
    }
}

/// Poll background LM Studio and batch generation tasks once per frame.
pub(crate) fn poll(app: &mut WordApp, ctx: &egui::Context) {
    poll_chat(app, ctx);
    poll_batch(app, ctx);
}

fn poll_chat(app: &mut WordApp, ctx: &egui::Context) {
    let Some(rx) = app.assistant.pending_reply.as_ref() else {
        return;
    };
    match rx.try_recv() {
        Ok(res) => {
            app.assistant.pending_reply = None;
            match res {
                Ok(text) => {
                    let actions = extract_action_blocks(&text);
                    let mut msg = ChatMessage { role: "assistant", content: text, actions: actions.clone(), applied: false };
                    if app.assistant.mode == AssistantMode::FullAgentic && app.assistant.auto_apply_agentic && !actions.is_empty() {
                        apply_agent_actions(app, &actions);
                        msg.applied = true;
                    }
                    app.assistant.messages.push(msg);
                }
                Err(err) => {
                    app.assistant.messages.push(ChatMessage {
                        role: "assistant",
                        content: format!("Error LM Studio: {err}"),
                        actions: Vec::new(),
                        applied: true,
                    });
                }
            }
            ctx.request_repaint();
        }
        Err(mpsc::TryRecvError::Empty) => {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            app.assistant.pending_reply = None;
        }
    }
}

fn poll_batch(app: &mut WordApp, ctx: &egui::Context) {
    let Some(rx) = app.assistant.pending_batch.as_ref() else {
        return;
    };
    match rx.try_recv() {
        Ok(res) => {
            app.assistant.pending_batch = None;
            app.assistant.batch_status = Some(match res {
                Ok(report) => format!("Selesai: {}/{} berhasil ({} gagal)", report.succeeded, report.total, report.failed),
                Err(err) => format!("Batch gagal: {err}"),
            });
            ctx.request_repaint();
        }
        Err(mpsc::TryRecvError::Empty) => {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        Err(mpsc::TryRecvError::Disconnected) => {
            app.assistant.pending_batch = None;
        }
    }
}

/// Draw the AI Chat & Batch Generator task pane.
pub(crate) fn show(app: &mut WordApp, ui: &mut Ui) {
    ui.heading("AI & Batch Generator");
    ui.separator();

    draw_mode_and_server(app, ui);
    ui.separator();
    draw_batch_section(app, ui);
    ui.separator();
    draw_chat_section(app, ui);
}

fn draw_mode_and_server(app: &mut WordApp, ui: &mut Ui) {
    ui.horizontal(|ui| {
        ui.label("Mode:");
        ui.selectable_value(&mut app.assistant.mode, AssistantMode::TemplateMapping, "Template & Mapping");
        ui.selectable_value(&mut app.assistant.mode, AssistantMode::FullAgentic, "Full Agentic");
    });
    if app.assistant.mode == AssistantMode::FullAgentic {
        ui.checkbox(&mut app.assistant.auto_apply_agentic, "Auto-apply aksi ke dokumen");
    }
    ui.collapsing("Pengaturan LM Studio", |ui| {
        ui.label("Endpoint URL:");
        ui.text_edit_singleline(&mut app.assistant.lm_studio_url);
        ui.label("Model ID:");
        ui.text_edit_singleline(&mut app.assistant.model_name);
    });
}

fn draw_batch_section(app: &mut WordApp, ui: &mut Ui) {
    ui.collapsing("Batch Generator (10-20 Dokumen)", |ui| {
        if ui.button("Scan {{placeholder}} di Dokumen Aktif").clicked() {
            app.assistant.detected_placeholders = wordcraft_engine::batch::extract_placeholders(&app.session.doc);
            if app.assistant.template_path.is_empty()
                && let Some(p) = &app.session.path
            {
                app.assistant.template_path = p.display().to_string();
            }
        }
        if !app.assistant.detected_placeholders.is_empty() {
            ui.label(format!("Ditemukan: {}", app.assistant.detected_placeholders.join(", ")));
        }
        ui.label("Template .docx:");
        ui.text_edit_singleline(&mut app.assistant.template_path);
        ui.label("Config .json (opsional):");
        ui.text_edit_singleline(&mut app.assistant.config_path);
        ui.label("Data JSON (file / folder):");
        ui.text_edit_singleline(&mut app.assistant.data_path);
        ui.label("Folder Output:");
        ui.text_edit_singleline(&mut app.assistant.output_dir);
        ui.horizontal(|ui| {
            ui.checkbox(&mut app.assistant.export_docx, ".docx");
            ui.checkbox(&mut app.assistant.export_pdf, ".pdf");
            ui.checkbox(&mut app.assistant.export_png, ".png");
        });
        let running = app.assistant.pending_batch.is_some();
        if ui.add_enabled(!running, egui::Button::new(if running { "Memproses..." } else { "Jalankan Batch" })).clicked() {
            start_batch_from_state(app);
        }
        if let Some(status) = &app.assistant.batch_status {
            ui.label(status);
        }
    });
}

fn draw_chat_section(app: &mut WordApp, ui: &mut Ui) {
    let mut pending_apply: Option<usize> = None;
    egui::ScrollArea::vertical().max_height(280.0).stick_to_bottom(true).show(ui, |ui| {
        for (idx, msg) in app.assistant.messages.iter().enumerate() {
            let prefix = if msg.role == "user" { "Kamu" } else { "AI" };
            ui.strong(format!("{prefix}:"));
            ui.label(&msg.content);
            if !msg.actions.is_empty() && !msg.applied && ui.button(format!("Terapkan {} Aksi", msg.actions.len())).clicked() {
                pending_apply = Some(idx);
            }
            ui.add_space(4.0);
        }
    });

    if let Some(idx) = pending_apply
        && let Some(msg) = app.assistant.messages.get(idx).cloned()
    {
        apply_agent_actions(app, &msg.actions);
        if let Some(m) = app.assistant.messages.get_mut(idx) {
            m.applied = true;
        }
    }

    ui.add_space(4.0);
    let busy = app.assistant.pending_reply.is_some();
    ui.add(egui::TextEdit::multiline(&mut app.assistant.input_draft).desired_rows(2).hint_text("Tanya atau perintah ke LM Studio..."));
    ui.horizontal(|ui| {
        let can_send = !busy && !app.assistant.input_draft.trim().is_empty();
        if ui.add_enabled(can_send, egui::Button::new(if busy { "Menunggu AI..." } else { "Kirim" })).clicked() {
            send_chat_message(app);
        }
        if ui.button("Bersihkan").clicked() {
            app.assistant.messages.truncate(1);
        }
    });
}

fn send_chat_message(app: &mut WordApp) {
    let prompt = app.assistant.input_draft.trim().to_string();
    app.assistant.input_draft.clear();
    app.assistant.messages.push(ChatMessage { role: "user", content: prompt, actions: Vec::new(), applied: true });

    let placeholders = wordcraft_engine::batch::extract_placeholders(&app.session.doc);
    let sys_prompt = build_system_prompt(app.assistant.mode, &placeholders);
    let mut history = vec![json!({"role": "system", "content": sys_prompt})];
    for m in app.assistant.messages.iter().rev().take(8).collect::<Vec<_>>().into_iter().rev() {
        history.push(json!({"role": m.role, "content": m.content}));
    }

    let url = app.assistant.lm_studio_url.clone();
    let model = app.assistant.model_name.clone();
    let (tx, rx) = mpsc::channel();
    app.assistant.pending_reply = Some(rx);

    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(move || {
        let res = post_lm_studio(&url, &model, &history);
        let _ = tx.send(res);
    });
    #[cfg(target_arch = "wasm32")]
    let _ = tx.send(Err("LM Studio lokal hanya tersedia di aplikasi desktop".into()));
}

fn build_system_prompt(mode: AssistantMode, placeholders: &[String]) -> String {
    let ph_list = if placeholders.is_empty() { "belum ada".to_string() } else { placeholders.join(", ") };
    match mode {
        AssistantMode::TemplateMapping => format!(
            "Kamu adalah asisten perancang template WordCraft (bahasa Indonesia). \
             Placeholder terdeteksi di dokumen: [{ph_list}]. \
             Bantu user merancang struktur bagian, format penulisan, dan config JSON mapping \
             (field `outputPattern`, `formats`, `styleCommands`, `mappings` dengan `placeholder`, `source`, `mode`)."
        ),
        AssistantMode::FullAgentic => format!(
            "Kamu adalah agen WordCraft (bahasa Indonesia). Placeholder terdeteksi: [{ph_list}]. \
             Jika user meminta mengubah dokumen atau menjalankan batch, sertakan blok JSON:\n\
             ```wordcraft-actions\n[{{\"command\": \"edit.replaceAll\", \"params\": {{\"text\": \"...\", \"with\": \"...\"}}}}]\n```\n\
             Command tersedia: `edit.replaceAll`, `insert.text`, `page.margins`, `font.name`, `font.size`, atau `{{\"action\": \"run_batch\"}}`."
        ),
    }
}

fn extract_action_blocks(text: &str) -> Vec<Value> {
    let Some(start) = text.find("```wordcraft-actions") else {
        return Vec::new();
    };
    let after = &text[start + "```wordcraft-actions".len()..];
    let Some(end) = after.find("```") else {
        return Vec::new();
    };
    let json_str = after[..end].trim();
    serde_json::from_str::<Vec<Value>>(json_str).unwrap_or_default()
}

fn apply_agent_actions(app: &mut WordApp, actions: &[Value]) {
    for action in actions {
        if action.get("action").and_then(Value::as_str) == Some("run_batch") {
            start_batch_from_state(app);
            continue;
        }
        if let Some(cmd) = action.get("command").and_then(Value::as_str) {
            let params = action.get("params").cloned().unwrap_or_else(|| json!({}));
            let _ = app.run(cmd, params);
        }
    }
}

fn start_batch_from_state(app: &mut WordApp) {
    let template = app.assistant.template_path.trim().to_string();
    let data = app.assistant.data_path.trim().to_string();
    if template.is_empty() || data.is_empty() {
        app.assistant.batch_status = Some("Isi path Template .docx dan Data JSON terlebih dahulu.".into());
        return;
    }
    let config_path = app.assistant.config_path.trim().to_string();
    let out_dir = PathBuf::from(app.assistant.output_dir.trim());
    let mut formats = Vec::new();
    if app.assistant.export_docx {
        formats.push("docx".to_string());
    }
    if app.assistant.export_pdf {
        formats.push("pdf".to_string());
    }
    if app.assistant.export_png {
        formats.push("png".to_string());
    }
    let (tx, rx) = mpsc::channel();
    app.assistant.pending_batch = Some(rx);
    app.assistant.batch_status = Some("Menjalankan batch...".into());

    #[cfg(not(target_arch = "wasm32"))]
    std::thread::spawn(move || {
        let res = run_batch_worker(&template, &config_path, &data, out_dir, formats);
        let _ = tx.send(res);
    });
    #[cfg(target_arch = "wasm32")]
    let _ = tx.send(Err("Batch lokal hanya tersedia di aplikasi desktop".into()));
}

#[cfg(not(target_arch = "wasm32"))]
fn run_batch_worker(
    template: &str,
    config_path: &str,
    data: &str,
    output_dir: PathBuf,
    formats: Vec<String>,
) -> Result<BatchReport, String> {
    let config: Option<TemplateConfig> = if config_path.is_empty() {
        None
    } else {
        Some(wordcraft_engine::batch::load_template_config(PathBuf::from(config_path).as_path())?)
    };
    let records = wordcraft_engine::batch::load_records_from_path(PathBuf::from(data).as_path())?;
    let job = BatchJob {
        template_docx: PathBuf::from(template),
        config,
        records,
        output_dir,
        formats,
        png_page: 1,
        png_scale: 2.0,
    };
    wordcraft_engine::batch::run_batch(&job)
}

/// Minimal HTTP/1.1 POST client over `std::net::TcpStream` for local LM Studio servers.
#[cfg(not(target_arch = "wasm32"))]
fn post_lm_studio(url: &str, model: &str, messages: &[Value]) -> Result<String, String> {
    let (host_port, path) = parse_http_url(url)?;
    let addr: SocketAddr = host_port
        .to_socket_addrs()
        .map_err(|e| format!("resolve {host_port}: {e}"))?
        .next()
        .ok_or_else(|| format!("no address for {host_port}"))?;

    let body = serde_json::to_string(&json!({
        "model": model,
        "messages": messages,
        "temperature": 0.3,
        "stream": false
    }))
    .map_err(|e| e.to_string())?;

    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .map_err(|e| format!("gagal konek ke LM Studio ({host_port}): {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).map_err(|e| format!("send error: {e}"))?;

    let mut raw = String::new();
    stream.read_to_string(&mut raw).map_err(|e| format!("read error: {e}"))?;
    let (_, json_body) = raw.split_once("\r\n\r\n").ok_or_else(|| "invalid HTTP response".to_string())?;
    let parsed: Value = serde_json::from_str(json_body.trim()).map_err(|e| format!("invalid JSON response: {e}"))?;
    parsed
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("LM Studio response missing content: {json_body}"))
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_http_url(url: &str) -> Result<(String, String), String> {
    let rest = url.trim().strip_prefix("http://").ok_or_else(|| "URL harus diawali http://".to_string())?;
    match rest.split_once('/') {
        Some((hp, p)) => Ok((hp.to_string(), format!("/{p}"))),
        None => Ok((rest.to_string(), "/v1/chat/completions".to_string())),
    }
}
