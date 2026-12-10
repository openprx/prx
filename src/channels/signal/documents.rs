pub(super) fn attachment_max_bytes(content_type: &str, config: &crate::config::MediaConfig) -> usize {
    let mebibytes = if content_type.starts_with("audio/") {
        config.max_audio_size_mb.clamp(1, 100)
    } else if content_type.starts_with("video/") {
        config.max_video_size_mb.clamp(1, 500)
    } else {
        20
    };
    mebibytes.saturating_mul(1024 * 1024)
}

/// Run an external command and return its stdout as a string (if successful and non-empty).
async fn run_command(cmd: &str, args: &[&str]) -> Option<String> {
    let output = tokio::process::Command::new(cmd)
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .ok()?;
    if output.status.success() {
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        if text.trim().is_empty() { None } else { Some(text) }
    } else {
        tracing::debug!("run_command {cmd} failed: {}", String::from_utf8_lossy(&output.stderr));
        None
    }
}

/// Return true if the file should be treated as plain text (read directly).
fn is_text_file(content_type: &str, ext: &str) -> bool {
    content_type.starts_with("text/")
        || matches!(
            ext,
            "txt"
                | "csv"
                | "json"
                | "xml"
                | "yaml"
                | "yml"
                | "toml"
                | "md"
                | "html"
                | "log"
                | "ini"
                | "conf"
                | "cfg"
                | "env"
                | "rs"
                | "py"
                | "js"
                | "ts"
                | "go"
                | "java"
                | "c"
                | "cpp"
                | "h"
                | "sh"
                | "sql"
                | "vue"
                | "svelte"
                | "jsx"
                | "tsx"
                | "rb"
                | "php"
                | "swift"
                | "kt"
                | "cs"
                | "r"
        )
}

/// Extract readable text from a document file.
/// Returns None if extraction failed or file type is not supported.
pub(super) async fn extract_document_text(path: &str, content_type: &str, filename: &str) -> Option<String> {
    let ext = std::path::Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    // Plain text files — read directly
    if is_text_file(content_type, &ext) {
        return tokio::fs::read_to_string(path).await.ok();
    }

    // PDF → pdftotext
    if ext == "pdf" || content_type == "application/pdf" {
        return run_command("pdftotext", &[path, "-"]).await;
    }

    // XLSX / XLS → openpyxl or xlsx2csv
    if ext == "xlsx" || ext == "xls" || content_type.contains("spreadsheet") || content_type.contains("ms-excel") {
        let script = "import sys; import openpyxl; wb=openpyxl.load_workbook(sys.argv[1], read_only=True, data_only=True); \
            [print('\\n=== ' + ws.title + ' ===\\n' + '\\n'.join('\\t'.join(str(c.value or '') for c in row) for row in ws.iter_rows())) for ws in wb.worksheets]";
        if let Some(t) = run_command("python3", &["-c", script, path]).await {
            return Some(t);
        }
        return run_command("xlsx2csv", &[path]).await;
    }

    // DOCX → python-docx or pandoc
    if ext == "docx" || content_type.contains("wordprocessingml") {
        let script = "import sys; from docx import Document; d=Document(sys.argv[1]); \
            print('\\n'.join(p.text for p in d.paragraphs if p.text.strip()))";
        if let Some(t) = run_command("python3", &["-c", script, path]).await {
            return Some(t);
        }
        return run_command("pandoc", &["-t", "plain", path]).await;
    }

    // PPTX → python-pptx or pandoc
    if ext == "pptx" || content_type.contains("presentationml") {
        let script = "import sys; from pptx import Presentation; prs=Presentation(sys.argv[1]); \
            [print(shape.text) for slide in prs.slides for shape in slide.shapes if hasattr(shape, 'text') and shape.text.strip()]";
        if let Some(t) = run_command("python3", &["-c", script, path]).await {
            return Some(t);
        }
        return run_command("pandoc", &["-t", "plain", path]).await;
    }

    // RTF → unrtf or pandoc
    if ext == "rtf" || content_type.contains("rtf") {
        if let Some(t) = run_command("unrtf", &["--text", path]).await {
            return Some(t);
        }
        return run_command("pandoc", &["-t", "plain", path]).await;
    }

    // EPUB → pandoc
    if ext == "epub" || content_type == "application/epub+zip" {
        return run_command("pandoc", &["-t", "plain", path]).await;
    }

    // Fallback: try pandoc for anything else (DOC, ODT, etc.)
    run_command("pandoc", &["-t", "plain", path]).await
}
