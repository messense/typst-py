use chrono::{Datelike, Timelike};
use codespan_reporting::diagnostic::{Diagnostic, Label};
use codespan_reporting::term::{self, termcolor};
use ecow::eco_format;
use typst::WorldExt;
use typst::diag::{At, Severity, SourceDiagnostic, SourceResult, StrResult, Warned, bail};
use typst::foundations::Datetime;
use typst::syntax::{DiagSpan, FileId, Lines, Span};
use typst_html::HtmlDocument;
use typst_layout::PagedDocument;

use crate::{CreationTimestamp, world::SystemWorld};

type CodespanResult<T> = Result<T, CodespanError>;
type CodespanError = codespan_reporting::files::Error;

type CompileSuccess = (Vec<Vec<u8>>, Vec<SourceDiagnostic>);
type CompileError = (Vec<SourceDiagnostic>, Vec<SourceDiagnostic>);

impl SystemWorld {
    /// Compile and return structured diagnostics for error handling
    pub fn compile_with_diagnostics(
        &mut self,
        format: Option<&str>,
        ppi: Option<f32>,
        pdf_standards: &[typst_pdf::PdfStandard],
        creation_timestamp: Option<&CreationTimestamp>,
        pretty: bool,
        pdf_tags: bool,
    ) -> Result<CompileSuccess, CompileError> {
        if let Some(creation_timestamp) = creation_timestamp {
            self.set_now(creation_timestamp.local());
        }

        let normalized_format = format.unwrap_or("pdf").to_ascii_lowercase();

        let Warned { output, warnings } = match normalized_format.as_str() {
            "html" => self.compile_and_export_html(pretty),
            "pdf" | "png" | "svg" => self.compile_and_export_paged(
                normalized_format.as_str(),
                ppi,
                pdf_standards,
                creation_timestamp,
                pretty,
                pdf_tags,
            ),
            _ => return Err((vec![], vec![])),
        };

        match output {
            Ok(data) => Ok((data, warnings.to_vec())),
            Err(errors) => Err((errors.to_vec(), warnings.to_vec())),
        }
    }

    /// Compile and export paginated formats (PDF, PNG, SVG) - similar to compile_and_export in typst-cli
    fn compile_and_export_paged(
        &mut self,
        format: &str,
        ppi: Option<f32>,
        pdf_standards: &[typst_pdf::PdfStandard],
        creation_timestamp: Option<&CreationTimestamp>,
        pretty: bool,
        pdf_tags: bool,
    ) -> Warned<SourceResult<Vec<Vec<u8>>>> {
        let Warned { output, warnings } = typst::compile::<PagedDocument>(self);
        // Evict comemo cache to limit memory usage after compilation
        comemo::evict(self.cache_max_age());

        let result = output.and_then(|document| match format {
            "pdf" => {
                check_pdf_tags(pdf_standards, pdf_tags).at(Span::detached())?;
                let standards = typst_pdf::PdfStandards::new(pdf_standards)
                    .map_err(|e| eco_format!("PDF standards error: {:?}", e))
                    .at(Span::detached())?;
                export_pdf(
                    &document,
                    self,
                    standards,
                    creation_timestamp,
                    pretty,
                    pdf_tags,
                )
                .map(|pdf| vec![pdf])
            }
            "png" => export_image(&document, ImageExportFormat::Png, ppi).at(Span::detached()),
            "svg" => {
                export_image(&document, ImageExportFormat::Svg { pretty }, ppi).at(Span::detached())
            }
            _ => unreachable!(),
        });

        Warned {
            output: result,
            warnings,
        }
    }

    /// Compile and export HTML format - similar to compile_and_export in typst-cli
    fn compile_and_export_html(&mut self, pretty: bool) -> Warned<SourceResult<Vec<Vec<u8>>>> {
        let Warned { output, warnings } = typst::compile::<HtmlDocument>(self);
        // Evict comemo cache to limit memory usage after compilation
        comemo::evict(self.cache_max_age());

        let result =
            output.and_then(|document| export_html(&document, self, pretty).map(|html| vec![html]));

        Warned {
            output: result,
            warnings,
        }
    }
}

/// Export to a html.
#[inline]
fn export_html(
    document: &HtmlDocument,
    _world: &SystemWorld,
    pretty: bool,
) -> SourceResult<Vec<u8>> {
    let buffer = typst_html::html(document, &typst_html::HtmlOptions { pretty })?;
    Ok(buffer.into())
}

/// Export to a PDF.
#[inline]
fn export_pdf(
    document: &PagedDocument,
    _world: &SystemWorld,
    standards: typst_pdf::PdfStandards,
    creation_timestamp: Option<&CreationTimestamp>,
    pretty: bool,
    pdf_tags: bool,
) -> SourceResult<Vec<u8>> {
    let timestamp = creation_timestamp
        .map(CreationTimestamp::pdf)
        .or_else(|| now().map(typst_pdf::Timestamp::new_utc));

    let buffer = typst_pdf::pdf(
        document,
        &typst_pdf::PdfOptions {
            ident: typst::foundations::Smart::Auto,
            timestamp,
            standards,
            tagged: pdf_tags,
            pretty,
            ..Default::default()
        },
    )?;
    Ok(buffer)
}

/// Reject disabling PDF tags for standards that require them, like the typst-cli
/// does for `--no-pdf-tags`.
fn check_pdf_tags(pdf_standards: &[typst_pdf::PdfStandard], pdf_tags: bool) -> StrResult<()> {
    const ACCESSIBLE: &[(typst_pdf::PdfStandard, &str)] = &[
        (typst_pdf::PdfStandard::A_1a, "PDF/A-1a"),
        (typst_pdf::PdfStandard::A_2a, "PDF/A-2a"),
        (typst_pdf::PdfStandard::A_3a, "PDF/A-3a"),
        (typst_pdf::PdfStandard::Ua_1, "PDF/UA-1"),
    ];

    if !pdf_tags {
        for (standard, name) in ACCESSIBLE {
            if pdf_standards.contains(standard) {
                bail!("cannot disable PDF tags when exporting a {name} document");
            }
        }
    }
    Ok(())
}

/// Get the current date and time in UTC.
fn now() -> Option<Datetime> {
    let now = chrono::Local::now().naive_utc();
    Datetime::from_ymd_hms(
        now.year(),
        now.month().try_into().ok()?,
        now.day().try_into().ok()?,
        now.hour().try_into().ok()?,
        now.minute().try_into().ok()?,
        now.second().try_into().ok()?,
    )
}

/// An image format to export in.
enum ImageExportFormat {
    Png,
    Svg { pretty: bool },
}

/// Export the frames to PNGs or SVGs.
fn export_image(
    document: &PagedDocument,
    fmt: ImageExportFormat,
    ppi: Option<f32>,
) -> StrResult<Vec<Vec<u8>>> {
    let mut buffers = Vec::new();
    for page in document.pages() {
        let buffer = match fmt {
            ImageExportFormat::Png => typst_render::render(
                page,
                &typst_render::RenderOptions {
                    pixel_per_pt: typst::utils::Scalar::new(f64::from(ppi.unwrap_or(144.0) / 72.0)),
                    render_bleed: false,
                },
            )
            .encode_png()
            .map_err(|err| eco_format!("failed to write PNG file ({err})"))?,
            ImageExportFormat::Svg { pretty } => {
                let svg = typst_svg::svg(
                    page,
                    &typst_svg::SvgOptions {
                        pretty,
                        ..Default::default()
                    },
                );
                svg.as_bytes().to_vec()
            }
        };
        buffers.push(buffer);
    }
    Ok(buffers)
}

/// Format diagnostic messages.\
pub fn format_diagnostics(
    world: &SystemWorld,
    errors: &[SourceDiagnostic],
    warnings: &[SourceDiagnostic],
) -> Result<String, codespan_reporting::files::Error> {
    let mut w = termcolor::Buffer::no_color();

    let config = term::Config {
        tab_width: 2,
        ..Default::default()
    };

    for diagnostic in warnings.iter().chain(errors.iter()) {
        let diag = match diagnostic.severity {
            Severity::Error => Diagnostic::error(),
            Severity::Warning => Diagnostic::warning(),
        }
        .with_message(diagnostic.message.clone())
        .with_notes(
            diagnostic
                .hints
                .iter()
                .map(|e| (eco_format!("hint: {}", e.v)).into())
                .collect(),
        )
        .with_labels(label(world, diagnostic.span).into_iter().collect());

        term::emit_to_write_style(&mut w, &config, world, &diag)?;

        // Stacktrace-like helper diagnostics.
        for point in &diagnostic.trace {
            let message = point.v.to_string();
            let help = Diagnostic::help()
                .with_message(message)
                .with_labels(label(world, point.span).into_iter().collect());

            term::emit_to_write_style(&mut w, &config, world, &help)?;
        }
    }

    let s = String::from_utf8(w.into_inner()).unwrap();
    Ok(s)
}

/// Create a label for a span.
fn label(world: &SystemWorld, span: impl Into<DiagSpan>) -> Option<Label<FileId>> {
    let span = span.into();
    Some(Label::primary(span.id()?, world.range(span)?))
}

impl<'a> codespan_reporting::files::Files<'a> for SystemWorld {
    type FileId = FileId;
    type Name = String;
    type Source = Lines<String>;

    fn name(&'a self, id: FileId) -> CodespanResult<Self::Name> {
        let vpath = id.vpath();
        Ok(
            if let typst::syntax::VirtualRoot::Package(package) = id.root() {
                format!("{package}{}", vpath.get_with_slash())
            } else {
                // Try to express the path relative to the working directory.
                vpath
                    .realize(self.root())
                    .ok()
                    .and_then(|abs| pathdiff::diff_paths(abs, self.workdir()))
                    .as_deref()
                    .unwrap_or_else(|| std::path::Path::new(vpath.get_without_slash()))
                    .to_string_lossy()
                    .into()
            },
        )
    }

    fn source(&'a self, id: FileId) -> CodespanResult<Self::Source> {
        Ok(self.lookup(id))
    }

    fn line_index(&'a self, id: FileId, given: usize) -> CodespanResult<usize> {
        let source = self.lookup(id);
        source
            .byte_to_line(given)
            .ok_or_else(|| CodespanError::IndexTooLarge {
                given,
                max: source.len_bytes(),
            })
    }

    fn line_range(&'a self, id: FileId, given: usize) -> CodespanResult<std::ops::Range<usize>> {
        let source = self.lookup(id);
        source
            .line_to_range(given)
            .ok_or_else(|| CodespanError::LineTooLarge {
                given,
                max: source.len_lines(),
            })
    }

    fn column_number(&'a self, id: FileId, _: usize, given: usize) -> CodespanResult<usize> {
        let source = self.lookup(id);
        source.byte_to_column(given).ok_or_else(|| {
            let max = source.len_bytes();
            if given <= max {
                CodespanError::InvalidCharBoundary { given }
            } else {
                CodespanError::IndexTooLarge { given, max }
            }
        })
    }
}
