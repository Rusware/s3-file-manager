//! Quick look at a file: text, images and PDF pages, read from S3 only as far as needed.

use crate::s3::{self, R, S3};
use crate::theme::{self, icon};
use eframe::egui;
use egui::RichText;
use std::sync::Arc;

/// Text is read up to this much; the rest is cut off with a note.
const TEXT_MAX: u64 = 512 * 1024;
const IMAGE_MAX: u64 = 25 * 1024 * 1024;
const PDF_MAX: u64 = 60 * 1024 * 1024;

/// What a preview shows once loaded.
pub enum Loaded {
    Text {
        text: String,
        truncated: bool,
    },
    Image(Vec<u8>),
    Pdf {
        bytes: Arc<Vec<u8>>,
        page: u32,
        pages: u32,
        png: Vec<u8>,
    },
    /// Why there is nothing to show.
    Nothing(String),
}

pub struct Preview {
    pub bucket: String,
    pub key: String,
    /// `None` while loading.
    pub shown: Option<R<Loaded>>,
    /// Bumped per load so a slow, superseded load is ignored.
    pub generation: u64,
}

impl Preview {
    /// The address the image loader caches this preview's picture under.
    pub fn uri(&self) -> String {
        let page = match &self.shown {
            Some(Ok(Loaded::Pdf { page, .. })) => *page,
            _ => 0,
        };
        format!("bytes://preview/{}/{}/{}/{page}", self.generation, self.bucket, self.key)
    }
}

enum Kind {
    Text,
    Image,
    Pdf,
    /// Shown as text if it turns out to be text.
    Unknown,
}

fn kind(key: &str) -> Kind {
    match theme::extension(key).as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => Kind::Image,
        "pdf" => Kind::Pdf,
        "txt" | "md" | "log" | "csv" | "tsv" | "json" | "xml" | "yaml" | "yml" | "toml" | "ini" | "conf" | "html" | "htm" | "css"
        | "js" | "mjs" | "ts" | "py" | "rs" | "cs" | "java" | "go" | "sh" | "ps1" | "sql" | "svg" | "map" | "env" => Kind::Text,
        _ => Kind::Unknown,
    }
}

/// Reads as much of the object as the preview needs, and turns it into something to show.
pub async fn load(s3: Arc<S3>, bucket: String, key: String) -> R<Loaded> {
    let too_big = |total: u64| Loaded::Nothing(format!("Too large to preview ({}). Download it to open it.", s3::human(total)));
    match kind(&key) {
        Kind::Image => {
            let (bytes, total) = s3.read(&bucket, &key, IMAGE_MAX).await?;
            Ok(if total > IMAGE_MAX { too_big(total) } else { Loaded::Image(bytes) })
        }
        Kind::Pdf => {
            let (bytes, total) = s3.read(&bucket, &key, PDF_MAX).await?;
            if total > PDF_MAX {
                return Ok(too_big(total));
            }
            let bytes = Arc::new(bytes);
            let pdf = bytes.clone();
            let (png, pages) = tokio::task::spawn_blocking(move || render_pdf(&pdf, 0)).await.map_err(|e| e.to_string())??;
            Ok(Loaded::Pdf { bytes, page: 0, pages, png })
        }
        kind @ (Kind::Text | Kind::Unknown) => {
            let (bytes, total) = s3.read(&bucket, &key, TEXT_MAX).await?;
            // A NUL in the first few KB means binary: showing it as text would be noise.
            if matches!(kind, Kind::Unknown) && (bytes[..bytes.len().min(8192)].contains(&0) || std::str::from_utf8(&bytes).is_err()) {
                return Ok(Loaded::Nothing("No preview for this kind of file.".into()));
            }
            let truncated = total > bytes.len() as u64;
            let mut text = String::from_utf8_lossy(&bytes).into_owned();
            if !truncated && theme::extension(&key) == "json" {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                    text = serde_json::to_string_pretty(&value).unwrap_or(text);
                }
            }
            Ok(Loaded::Text { text, truncated })
        }
    }
}

/// Renders one page of a PDF as a PNG with the PDF engine built into Windows. Returns the PNG and the page count.
#[cfg(windows)]
pub fn render_pdf(bytes: &[u8], index: u32) -> R<(Vec<u8>, u32)> {
    use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
    use windows::Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream};
    let run = || -> windows::core::Result<(Vec<u8>, u32)> {
        let input = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&input)?;
        writer.WriteBytes(bytes)?;
        writer.StoreAsync()?.join()?;
        writer.DetachStream()?;
        input.Seek(0)?;
        let doc = PdfDocument::LoadFromStreamAsync(&input)?.join()?;
        let pages = doc.PageCount()?;
        let page = doc.GetPage(index.min(pages.saturating_sub(1)))?;
        let options = PdfPageRenderOptions::new()?;
        // Twice the page's own size, so it stays sharp on high-DPI screens and when the panel is wide.
        options.SetDestinationWidth((page.Size()?.Width * 2.0).clamp(800.0, 1800.0) as u32)?;
        let output = InMemoryRandomAccessStream::new()?;
        page.RenderWithOptionsToStreamAsync(&output, &options)?.join()?;
        let size = output.Size()? as u32;
        let reader = DataReader::CreateDataReader(&output.GetInputStreamAt(0)?)?;
        reader.LoadAsync(size)?.join()?;
        let mut png = vec![0; size as usize];
        reader.ReadBytes(&mut png)?;
        Ok((png, pages))
    };
    run().map_err(|e| format!("This PDF could not be shown ({e}). Download it to open it."))
}

#[cfg(not(windows))]
pub fn render_pdf(_: &[u8], _: u32) -> R<(Vec<u8>, u32)> {
    Err("PDF preview needs Windows. Download the file to open it.".into())
}

/// What the preview panel asks the app to do.
pub enum Ask {
    Close,
    Page(u32),
    Download,
}

/// Draws the preview panel's contents.
pub fn show(ui: &mut egui::Ui, preview: &Preview) -> Option<Ask> {
    let mut ask = None;
    let name = preview.key.rsplit('/').next().unwrap_or(&preview.key);
    egui::Sides::new().shrink_left().show(
        ui,
        |ui| {
            ui.add(egui::Label::new(RichText::new(name).family(theme::bold())).truncate()).on_hover_text(&preview.key);
        },
        |ui| {
            theme::flat(ui);
            if theme::icon_button(ui, icon::CLOSE, "Close the preview (Space)").clicked() {
                ask = Some(Ask::Close);
            }
            if theme::icon_button(ui, icon::DOWNLOAD, "Download").clicked() {
                ask = Some(Ask::Download);
            }
        },
    );
    ui.separator();
    match &preview.shown {
        None => {
            ui.centered_and_justified(|ui| ui.spinner());
        }
        Some(Err(e)) => theme::empty_state(ui, icon::WARNING, "Couldn't preview this file", e),
        Some(Ok(Loaded::Nothing(why))) => theme::empty_state(ui, theme::file_icon(name), "No preview", why),
        Some(Ok(Loaded::Text { text, truncated })) => {
            if *truncated {
                ui.label(RichText::new(format!("Showing the first {}.", s3::human(TEXT_MAX))).small().weak());
            }
            egui::ScrollArea::both().auto_shrink(false).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(text.as_str()).monospace()).extend());
            });
        }
        Some(Ok(Loaded::Image(bytes))) => {
            let image = egui::Image::from_bytes(preview.uri(), bytes.clone()).max_size(ui.available_size()).maintain_aspect_ratio(true);
            ui.centered_and_justified(|ui| ui.add(image));
        }
        Some(Ok(Loaded::Pdf { page, pages, png, .. })) => {
            ui.horizontal(|ui| {
                theme::flat(ui);
                if ui.add_enabled(*page > 0, egui::Button::new(icon::BACK)).on_hover_text("Previous page").clicked() {
                    ask = Some(Ask::Page(page - 1));
                }
                ui.label(format!("Page {} of {pages}", page + 1));
                if ui.add_enabled(page + 1 < *pages, egui::Button::new(icon::FORWARD)).on_hover_text("Next page").clicked() {
                    ask = Some(Ask::Page(page + 1));
                }
            });
            egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
                let width = ui.available_width();
                ui.add(
                    egui::Image::from_bytes(preview.uri(), png.clone())
                        .fit_to_exact_size(egui::vec2(width, width * 1.5))
                        .maintain_aspect_ratio(true),
                );
            });
        }
    }
    ask
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// A one-page PDF, written by hand: Windows must be able to render it.
    #[test]
    fn renders_a_pdf_page() {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] >>",
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            pdf.extend(format!("{} 0 obj {body} endobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for o in offsets {
            pdf.extend(format!("{o:010} 00000 n \n").as_bytes());
        }
        pdf.extend(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF", objects.len() + 1).as_bytes());
        let (png, pages) = render_pdf(&pdf, 0).expect("rendered");
        assert_eq!(pages, 1);
        assert_eq!(&png[1..4], b"PNG");
    }
}
