use std::fs;
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, bail};
use oblyx::convert::{
    ConvertOptions, Fmt, ZipSink, collect_inputs, convert_job, convert_job_sink, plan_jobs,
};
use oblyx::doc::{Document, Item, Page, ShapeEl, ShapeKind, Sticky, Stroke, TextBox};

static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Result<Self> {
        for attempt in 0..100u32 {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "oblyx-integration-{name}-{}-{seq}-{attempt}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).with_context(|| format!("create {}", path.display())),
            }
        }
        bail!("could not allocate a unique temporary directory for {name}")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn rich_pages() -> Vec<Page> {
    vec![Page {
        uuid: "integration-page".into(),
        width: 595.28,
        height: 841.89,
        items: vec![
            Item::Stroke(Stroke {
                points: vec![[40.0, 60.0], [150.0, 95.0], [260.0, 70.0]],
                width: 2.5,
                rgba: [30.0 / 255.0, 27.0 / 255.0, 27.0 / 255.0, 1.0],
                dash: None,
                parented: false,
            }),
            Item::Stroke(Stroke {
                points: vec![[45.0, 130.0], [120.0, 165.0], [230.0, 145.0]],
                width: 4.0,
                rgba: [0.1, 0.25, 0.85, 1.0],
                dash: Some([6.0, 3.0]),
                parented: false,
            }),
            Item::Shape(ShapeEl {
                kind: ShapeKind::Rect,
                x: 320.0,
                y: 70.0,
                w: 130.0,
                h: 90.0,
                points: Vec::new(),
                rotation: 0.0,
                fill: [0.75, 0.88, 1.0, 0.45],
                stroke: [0.05, 0.25, 0.75, 1.0],
                width: 2.0,
                dash: None,
                radius: 4.0,
                uuid: None,
                from_f9: false,
            }),
            Item::Text(TextBox {
                x: 55.0,
                y: 230.0,
                size: 18.0,
                text: "Integration text".into(),
                font: None,
                rgb: [0.1, 0.1, 0.1],
                bold: false,
            }),
            Item::Sticky(Sticky {
                x: 320.0,
                y: 230.0,
                w: 150.0,
                h: 110.0,
                rgb: [1.0, 0.85, 0.25],
            }),
        ],
    }]
}

fn assert_zip_entry(bytes: &[u8], name: &str) -> Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).context("open zip archive")?;
    let mut entry = archive
        .by_name(name)
        .with_context(|| format!("zip entry {name}"))?;
    let mut data = Vec::new();
    entry
        .read_to_end(&mut data)
        .with_context(|| format!("read zip entry {name}"))?;
    assert!(!data.is_empty(), "zip entry {name} is empty");
    Ok(())
}

fn write_fixture_inputs(dir: &Path) -> Result<(PathBuf, PathBuf)> {
    fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    let doc = Document::empty();
    let pages = rich_pages();
    let goodnotes = oblyx::goodnotes_write::write_goodnotes_to_vec(&pages, &doc)?;
    let ntb = oblyx::ntb_write::write_ntb_to_vec(&pages, &doc, "Integration")?;
    assert_zip_entry(&goodnotes, "schema.pb")?;
    assert_zip_entry(&ntb, "noteBundle")?;

    let goodnotes_path = dir.join("rich.goodnotes");
    let ntb_path = dir.join("rich.ntb");
    fs::write(&goodnotes_path, goodnotes)
        .with_context(|| format!("write {}", goodnotes_path.display()))?;
    fs::write(&ntb_path, ntb).with_context(|| format!("write {}", ntb_path.display()))?;
    Ok((goodnotes_path, ntb_path))
}

fn options(formats: &[Fmt], output: &Path, true_black: bool) -> ConvertOptions {
    ConvertOptions {
        formats: formats.to_vec(),
        output: Some(output.to_path_buf()),
        dpi: 36.0,
        page: None,
        include_deleted: false,
        use_pdf_page_sizes: false,
        true_black,
    }
}

fn convert_one(input: &Path, formats: &[Fmt], output: &Path) -> Result<oblyx::convert::JobOutcome> {
    let files = collect_inputs(&[input.to_path_buf()])?;
    assert_eq!(files.len(), 1, "expected one input notebook");
    let jobs = plan_jobs(&files, formats, &Some(output.to_path_buf()));
    assert_eq!(jobs.len(), 1, "expected one conversion job");
    let opts = options(formats, output, false);
    opts.validate()?;
    convert_job(&jobs[0], &opts)
}

fn only_file_with_extension(dir: &Path, extension: &str) -> Result<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let path = entry?.path();
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case(extension))
        {
            files.push(path);
        }
    }
    assert_eq!(
        files.len(),
        1,
        "expected exactly one .{extension} file in {}",
        dir.display()
    );
    Ok(files.remove(0))
}

fn assert_page_outputs(output: &Path, stem: &str) -> Result<()> {
    let page_dir = output.join(stem);
    let svg_path = only_file_with_extension(&page_dir, "svg")?;
    let png_path = only_file_with_extension(&page_dir, "png")?;
    let svg = fs::read(&svg_path).with_context(|| format!("read {}", svg_path.display()))?;
    assert!(svg.starts_with(b"<svg"), "invalid SVG header");
    let png = fs::read(&png_path).with_context(|| format!("read {}", png_path.display()))?;
    assert!(png.starts_with(b"\x89PNG"), "invalid PNG header");

    let pdf_path = output.join(format!("{stem}.pdf"));
    let pdf = fs::read(&pdf_path).with_context(|| format!("read {}", pdf_path.display()))?;
    assert!(pdf.starts_with(b"%PDF-"), "invalid PDF header");

    let ntb = fs::read(output.join(format!("{stem}.ntb")))?;
    assert_zip_entry(&ntb, "noteBundle")?;
    let goodnotes = fs::read(output.join(format!("{stem}.goodnotes")))?;
    assert_zip_entry(&goodnotes, "schema.pb")?;
    Ok(())
}

fn assert_valid_pdf(path: &Path) -> Result<()> {
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    assert!(!bytes.is_empty(), "{} is empty", path.display());
    assert!(
        bytes.starts_with(b"%PDF-"),
        "{} has an invalid PDF header",
        path.display()
    );
    Ok(())
}

#[test]
fn goodnotes_input_converts_to_all_formats() -> Result<()> {
    let temp = TempDir::new("goodnotes-all")?;
    let input_dir = temp.path.join("input");
    let output = temp.path.join("output");
    let (goodnotes_input, _) = write_fixture_inputs(&input_dir)?;
    let formats = [Fmt::Svg, Fmt::Png, Fmt::Pdf, Fmt::Ntb, Fmt::Goodnotes];

    let outcome = convert_one(&goodnotes_input, &formats, &output)?;
    assert_eq!(outcome.pages, 1);
    assert_eq!(outcome.written, 5);
    assert_page_outputs(&output, "rich")
}

#[test]
fn ntb_input_converts_to_all_formats() -> Result<()> {
    let temp = TempDir::new("ntb-all")?;
    let input_dir = temp.path.join("input");
    let output = temp.path.join("output");
    let (_, ntb_input) = write_fixture_inputs(&input_dir)?;
    let formats = [Fmt::Svg, Fmt::Png, Fmt::Pdf, Fmt::Goodnotes, Fmt::Ntb];

    let outcome = convert_one(&ntb_input, &formats, &output)?;
    assert_eq!(outcome.pages, 1);
    assert_eq!(outcome.written, 5);
    assert_page_outputs(&output, "rich")
}

fn write_nested_archive(path: &Path, goodnotes: &[u8], ntb: &[u8]) -> Result<()> {
    let file = fs::File::create(path).with_context(|| format!("create {}", path.display()))?;
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("bundles/goodnotes/nested-good.goodnotes", opts)?;
    zip.write_all(goodnotes)?;
    zip.start_file("bundles/notability/nested-note.ntb", opts)?;
    zip.write_all(ntb)?;
    zip.finish()?;
    Ok(())
}

#[test]
fn nested_zip_inputs_convert_to_folder_and_zip_sink() -> Result<()> {
    let temp = TempDir::new("nested-zip")?;
    let input_dir = temp.path.join("input");
    let (goodnotes_input, ntb_input) = write_fixture_inputs(&input_dir)?;
    let goodnotes = fs::read(&goodnotes_input)?;
    let ntb = fs::read(&ntb_input)?;
    let archive_path = temp.path.join("nested-inputs.zip");
    write_nested_archive(&archive_path, &goodnotes, &ntb)?;

    let formats = [Fmt::Pdf];
    let inputs = collect_inputs(std::slice::from_ref(&archive_path))?;
    assert_eq!(inputs.len(), 2);

    let folder_output = temp.path.join("folder-output");
    let folder_jobs = plan_jobs(&inputs, &formats, &Some(folder_output.clone()));
    assert_eq!(folder_jobs.len(), 2);
    let folder_opts = options(&formats, &folder_output, false);
    for job in &folder_jobs {
        let outcome = convert_job(job, &folder_opts)?;
        assert_eq!(outcome.pages, 1);
        assert_eq!(outcome.written, 1);
    }
    let goodnotes_pdf = folder_output
        .join("bundles")
        .join("goodnotes")
        .join("nested-good.pdf");
    let ntb_pdf = folder_output
        .join("bundles")
        .join("notability")
        .join("nested-note.pdf");
    assert_valid_pdf(&goodnotes_pdf)?;
    assert_valid_pdf(&ntb_pdf)?;

    let zip_root = temp.path.join("zip-output-root");
    let zip_jobs = plan_jobs(&inputs, &formats, &Some(zip_root.clone()));
    let zip_opts = options(&formats, &zip_root, false);
    let sink = ZipSink::new(Cursor::new(Vec::new()));
    for job in &zip_jobs {
        convert_job_sink(job, &zip_opts, &sink, |_| {})?;
    }
    let packed = sink.finish()?.into_inner();
    assert!(!packed.is_empty());

    let mut archive = zip::ZipArchive::new(Cursor::new(packed)).context("open packed output")?;
    let mut names = (0..archive.len())
        .map(|i| archive.by_index(i).map(|entry| entry.name().to_string()))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    names.sort();
    assert_eq!(
        names,
        vec![
            "bundles/goodnotes/nested-good.pdf",
            "bundles/notability/nested-note.pdf",
        ]
    );
    for name in &names {
        let mut data = Vec::new();
        archive.by_name(name)?.read_to_end(&mut data)?;
        assert!(data.starts_with(b"%PDF-"), "entry {name} is not a PDF");
    }
    Ok(())
}

fn convert_svg(input: &Path, output: &Path, true_black: bool) -> Result<String> {
    let formats = [Fmt::Svg];
    let files = collect_inputs(&[input.to_path_buf()])?;
    let jobs = plan_jobs(&files, &formats, &Some(output.to_path_buf()));
    let opts = options(&formats, output, true_black);
    convert_job(&jobs[0], &opts)?;
    let svg_path = only_file_with_extension(&output.join("rich"), "svg")?;
    Ok(fs::read_to_string(svg_path)?)
}

#[test]
fn true_black_normalizes_near_black_pen_strokes() -> Result<()> {
    let temp = TempDir::new("true-black")?;
    let input_dir = temp.path.join("input");
    let (goodnotes_input, _) = write_fixture_inputs(&input_dir)?;

    let normal = convert_svg(&goodnotes_input, &temp.path.join("normal"), false)?;
    assert!(normal.contains("stroke=\"#1e1b1b\""));

    let black = convert_svg(&goodnotes_input, &temp.path.join("black"), true)?;
    assert!(black.contains("stroke=\"#000000\""));
    assert!(!black.contains("stroke=\"#1e1b1b\""));
    Ok(())
}
