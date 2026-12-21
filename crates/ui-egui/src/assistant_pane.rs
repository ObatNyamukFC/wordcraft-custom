//! Dynamic Batch Document Generator task pane.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use egui::Ui;
use wordcraft_engine::batch::{BatchJob, BatchReport, TemplateConfig};

use crate::WordApp;

/// Persistent app-wide state for the Batch Generator pane.
pub struct AssistantState {
    pub open: bool,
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

/// Poll background batch generation task once per frame.
pub(crate) fn poll(app: &mut WordApp, ctx: &egui::Context) {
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

/// Draw the Batch Generator task pane.
pub(crate) fn show(app: &mut WordApp, ui: &mut Ui) {
    ui.heading("Batch Generator");
    ui.separator();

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
    ui.separator();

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
