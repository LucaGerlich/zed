use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context as _;
use futures::channel::mpsc::UnboundedSender;
use gpui::{App, Context, Entity, WeakEntity};
use pgblade_core::classifier::classify_sql;
use pgblade_core::driver::DatabaseSession;
use pgblade_core::error::QueryError;
use pgblade_core::query::QueryClassification;
use pgblade_core::result::{CellValue, ColumnMeta, CursorToken, ExecutionOutcome};
use project::Project;
use ui::prelude::*;
use ui::{ContextMenu, PopoverMenu, Tooltip};

use crate::copy_formats::{
    csv_escape, delimited_header, delimited_row, insert_statement, insert_target, json_object,
    markdown_header, markdown_row, tsv_escape, unique_column_names,
};

pub(crate) const EXPORT_CHUNK_ROWS: usize = 5_000;

// Fixed so the statement boundaries do not depend on how rows are chunked.
const INSERT_STATEMENT_ROWS: usize = 1_000;

pub(crate) const EXPORT_REFUSAL_MESSAGE: &str =
    "Only read statements can be exported. Nothing was run.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExportFormat {
    Csv,
    Tsv,
    JsonLines,
    JsonArray,
    SqlInsert,
    Markdown,
}

pub(crate) const EXPORT_FORMAT_CHOICES: [(&str, ExportFormat); 6] = [
    ("CSV", ExportFormat::Csv),
    ("TSV", ExportFormat::Tsv),
    ("JSON lines", ExportFormat::JsonLines),
    ("JSON array", ExportFormat::JsonArray),
    ("SQL INSERT", ExportFormat::SqlInsert),
    ("Markdown", ExportFormat::Markdown),
];

impl ExportFormat {
    pub(crate) fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::JsonLines => "jsonl",
            Self::JsonArray => "json",
            Self::SqlInsert => "sql",
            Self::Markdown => "md",
        }
    }
}

pub(crate) struct ExportWriter {
    format: ExportFormat,
    columns: Vec<ColumnMeta>,
    json_names: Vec<String>,
    insert_prefix: String,
    insert_table: String,
    rows_written: usize,
    pending_insert_rows: Vec<Vec<CellValue>>,
}

impl ExportWriter {
    pub(crate) fn new(
        format: ExportFormat,
        columns: &[ColumnMeta],
        source_table: Option<&(String, String)>,
    ) -> Self {
        let (insert_prefix, insert_table) = insert_target(source_table);
        Self {
            format,
            columns: columns.to_vec(),
            json_names: unique_column_names(columns),
            insert_prefix,
            insert_table,
            rows_written: 0,
            pending_insert_rows: Vec::new(),
        }
    }

    pub(crate) fn header(&self) -> String {
        match self.format {
            ExportFormat::Csv => delimited_header(&self.columns, ",", "\r\n", csv_escape),
            ExportFormat::Tsv => delimited_header(&self.columns, "\t", "\n", tsv_escape),
            ExportFormat::JsonLines => String::new(),
            ExportFormat::JsonArray => "[".to_string(),
            ExportFormat::SqlInsert if self.columns.is_empty() => String::new(),
            ExportFormat::SqlInsert => self.insert_prefix.clone(),
            ExportFormat::Markdown => markdown_header(&self.columns),
        }
    }

    pub(crate) fn rows(&mut self, rows: &[Vec<CellValue>]) -> anyhow::Result<String> {
        match self.format {
            ExportFormat::Csv => Ok(rows
                .iter()
                .map(|row| delimited_row(row, ",", "\r\n", csv_escape))
                .collect()),
            ExportFormat::Tsv => Ok(rows
                .iter()
                .map(|row| delimited_row(row, "\t", "\n", tsv_escape))
                .collect()),
            ExportFormat::JsonLines => rows
                .iter()
                .map(|row| -> anyhow::Result<String> {
                    let object = json_object(&self.json_names, row);
                    let line =
                        serde_json::to_string(&object).context("failed to encode a JSON line")?;
                    Ok(format!("{line}\n"))
                })
                .collect(),
            ExportFormat::JsonArray => self.json_array_rows(rows),
            ExportFormat::SqlInsert => self.sql_insert_rows(rows),
            ExportFormat::Markdown if self.columns.is_empty() => Ok(String::new()),
            ExportFormat::Markdown => Ok(rows.iter().map(|row| markdown_row(row)).collect()),
        }
    }

    pub(crate) fn footer(&mut self) -> anyhow::Result<String> {
        match self.format {
            ExportFormat::JsonArray => Ok("\n]\n".to_string()),
            ExportFormat::SqlInsert if !self.pending_insert_rows.is_empty() => {
                let batch = std::mem::take(&mut self.pending_insert_rows);
                self.insert_statement_for(&batch)
            }
            _ => Ok(String::new()),
        }
    }

    fn json_array_rows(&mut self, rows: &[Vec<CellValue>]) -> anyhow::Result<String> {
        let mut text = String::new();
        for row in rows {
            let separator = if self.rows_written == 0 { "\n" } else { ",\n" };
            let object = serde_json::to_string(&json_object(&self.json_names, row))
                .context("failed to encode a JSON object")?;
            text.push_str(separator);
            text.push_str("  ");
            text.push_str(&object);
            self.rows_written += 1;
        }
        Ok(text)
    }

    fn sql_insert_rows(&mut self, rows: &[Vec<CellValue>]) -> anyhow::Result<String> {
        if self.columns.is_empty() {
            return Ok(String::new());
        }
        self.pending_insert_rows.extend(rows.iter().cloned());
        let mut text = String::new();
        while self.pending_insert_rows.len() >= INSERT_STATEMENT_ROWS {
            let batch: Vec<Vec<CellValue>> = self
                .pending_insert_rows
                .drain(..INSERT_STATEMENT_ROWS)
                .collect();
            text.push_str(&self.insert_statement_for(&batch)?);
        }
        Ok(text)
    }

    fn insert_statement_for(&self, batch: &[Vec<CellValue>]) -> anyhow::Result<String> {
        let slices: Vec<&[CellValue]> = batch.iter().map(Vec::as_slice).collect();
        insert_statement(&self.columns, &slices, &self.insert_table)
    }
}

pub(crate) fn suggested_file_name(
    source_table: Option<&(String, String)>,
    format: ExportFormat,
) -> String {
    let stem = source_table.map_or("result", |(_, table)| table.as_str());
    format!("{stem}.{}", format.extension())
}

pub(crate) fn default_export_directory(project_root: Option<PathBuf>) -> PathBuf {
    project_root
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir)
}

pub(crate) fn project_root_directory(project: &Entity<Project>, cx: &App) -> PathBuf {
    let root = project
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .map(|worktree| worktree.read(cx).abs_path().to_path_buf());
    default_export_directory(root)
}

/// Why `sql` cannot be exported, or `None` when it can. Only reads run: an export runs the
/// statement again in full, so a write or a row lock must not be repeated.
pub(crate) fn export_refusal(sql: &str) -> Option<&'static str> {
    (classify_sql(sql) != QueryClassification::Read).then_some(EXPORT_REFUSAL_MESSAGE)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ExportOutcome {
    Written { rows: u64 },
    Cancelled,
}

#[derive(Debug, Clone)]
pub(crate) struct ExportRequest {
    pub(crate) sql: String,
    pub(crate) format: ExportFormat,
    pub(crate) source_table: Option<(String, String)>,
    pub(crate) path: PathBuf,
}

struct FirstPage {
    columns: Vec<ColumnMeta>,
    rows: Vec<Vec<CellValue>>,
    has_more: bool,
}

/// Streams the rows of `request.sql` into `request.path`, reporting the running row count after
/// each chunk on `progress`.
///
/// The first page runs before the file is created, so a query that fails never touches a file
/// the user chose. Once the file exists, any failure or cancel deletes it, and the cursor is
/// closed on every exit path.
pub(crate) async fn export_rows(
    session: Arc<dyn DatabaseSession>,
    request: ExportRequest,
    cancel: Arc<AtomicBool>,
    progress: UnboundedSender<u64>,
) -> anyhow::Result<ExportOutcome> {
    let first = match session.execute_user(&request.sql, EXPORT_CHUNK_ROWS).await {
        Ok(outcome) => outcome,
        Err(QueryError::Cancelled) => return Ok(ExportOutcome::Cancelled),
        Err(error) => return Err(error.into()),
    };
    let ExecutionOutcome::Rows {
        columns,
        rows,
        has_more,
        cursor,
        ..
    } = first
    else {
        anyhow::bail!("the statement returned no rows to export");
    };
    let page = FirstPage {
        columns,
        rows,
        has_more,
    };
    let mut open_cursor = cursor;
    let (result, partial_path) = match create_partial_file(&request.path) {
        Ok((partial_path, file)) => (
            write_chunks(
                session.as_ref(),
                &request,
                page,
                BufWriter::new(file),
                &cancel,
                &progress,
                &mut open_cursor,
            )
            .await,
            Some(partial_path),
        ),
        Err(error) => (Err(error), None),
    };
    if let Some(token) = open_cursor
        && let Err(error) = session.close_cursor(token).await
    {
        tracing::warn!(%error, "failed to close the export cursor");
    }
    let Some(partial_path) = partial_path else {
        return result;
    };
    match result {
        Ok(ExportOutcome::Written { rows }) => {
            match publish_partial_file(&partial_path, &request.path) {
                Ok(()) => Ok(ExportOutcome::Written { rows }),
                Err(error) => Err(discard_partial_file(&partial_path, error)),
            }
        }
        Ok(ExportOutcome::Cancelled) => {
            delete_partial_file(&partial_path)?;
            Ok(ExportOutcome::Cancelled)
        }
        Err(error) => Err(discard_partial_file(&partial_path, error)),
    }
}

/// The export is written beside the chosen path and renamed onto it only on success, so a
/// file the user chose to overwrite is never truncated by a failed or cancelled export. The
/// name is unique, and `create_new` never reuses an existing file.
fn create_partial_file(target: &Path) -> anyhow::Result<(PathBuf, File)> {
    let directory = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let file_name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "export".to_string());
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let partial_path = directory.join(format!(
        ".{file_name}.{}-{stamp}.partial",
        std::process::id()
    ));
    let file = File::create_new(&partial_path).with_context(|| {
        format!(
            "failed to create the export file in {}",
            directory.display()
        )
    })?;
    Ok((partial_path, file))
}

fn publish_partial_file(partial_path: &Path, target: &Path) -> anyhow::Result<()> {
    std::fs::rename(partial_path, target)
        .with_context(|| format!("failed to write {}", target.display()))
}

fn discard_partial_file(partial_path: &Path, error: anyhow::Error) -> anyhow::Error {
    match delete_partial_file(partial_path) {
        Ok(()) => error,
        Err(removal) => error.context(format!("the partial file was not deleted: {removal:#}")),
    }
}

async fn write_chunks(
    session: &dyn DatabaseSession,
    request: &ExportRequest,
    page: FirstPage,
    mut file: BufWriter<File>,
    cancel: &AtomicBool,
    progress: &UnboundedSender<u64>,
    open_cursor: &mut Option<CursorToken>,
) -> anyhow::Result<ExportOutcome> {
    let mut writer =
        ExportWriter::new(request.format, &page.columns, request.source_table.as_ref());
    write_text(&mut file, &writer.header())?;

    let mut rows = page.rows;
    let mut has_more = page.has_more;
    let mut written: u64 = 0;
    loop {
        write_text(&mut file, &writer.rows(&rows)?)?;
        written += rows.len() as u64;
        report_progress(progress, written);
        if cancel.load(Ordering::SeqCst) {
            return Ok(ExportOutcome::Cancelled);
        }
        if !has_more {
            break;
        }
        let Some(token) = *open_cursor else {
            anyhow::bail!("the server stopped returning a cursor before the export finished");
        };
        let next = match session.fetch_more(token, EXPORT_CHUNK_ROWS).await {
            Ok(outcome) => outcome,
            Err(QueryError::Cancelled) => return Ok(ExportOutcome::Cancelled),
            Err(error) => return Err(error.into()),
        };
        let ExecutionOutcome::Rows {
            rows: next_rows,
            has_more: next_has_more,
            cursor: next_cursor,
            ..
        } = next
        else {
            anyhow::bail!("the server returned a command result while exporting rows");
        };
        rows = next_rows;
        has_more = next_has_more;
        *open_cursor = next_cursor;
    }

    write_text(&mut file, &writer.footer()?)?;
    file.flush().context("failed to write the export file")?;
    Ok(ExportOutcome::Written { rows: written })
}

fn report_progress(progress: &UnboundedSender<u64>, written: u64) {
    if let Err(error) = progress.unbounded_send(written) {
        tracing::debug!(%error, "export progress is no longer shown");
    }
}

fn write_text(file: &mut BufWriter<File>, text: &str) -> anyhow::Result<()> {
    file.write_all(text.as_bytes())
        .context("failed to write the export file")
}

fn delete_partial_file(path: &Path) -> anyhow::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("failed to delete {}", path.display())),
    }
}

pub(crate) fn export_popover<T: 'static>(
    id: &'static str,
    owner: WeakEntity<T>,
    export: fn(&mut T, ExportFormat, &mut Context<T>),
) -> impl IntoElement {
    PopoverMenu::new(id)
        .trigger(
            Button::new(format!("{id}-trigger"), "Export")
                .style(ButtonStyle::Subtle)
                .label_size(LabelSize::XSmall)
                .tooltip(Tooltip::text("Export the full result to a file")),
        )
        .menu(move |window, cx| {
            let owner = owner.clone();
            Some(ContextMenu::build(window, cx, move |menu, _window, _cx| {
                EXPORT_FORMAT_CHOICES
                    .iter()
                    .fold(menu, |menu, &(label, format)| {
                        let owner = owner.clone();
                        menu.entry(label, None, move |_window, cx| {
                            owner.update(cx, |this, cx| export(this, format, cx)).ok();
                        })
                    })
            }))
        })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use futures::StreamExt as _;
    use pgblade_core::connection::{
        ConnectionId, ConnectionProfile, Environment, SshConfig, SslMode,
    };
    use pgblade_core::driver::{DatabaseDriver, DatabaseSession};
    use pgblade_core::result::{CellValue, ColumnMeta};
    use pgblade_postgres::PostgresDriver;
    use tokio::runtime::Runtime;

    use super::*;
    use crate::copy_formats::{CopyFormat, CopyInput, format_rows};

    const ALL_FORMATS: [ExportFormat; 6] = [
        ExportFormat::Csv,
        ExportFormat::Tsv,
        ExportFormat::JsonLines,
        ExportFormat::JsonArray,
        ExportFormat::SqlInsert,
        ExportFormat::Markdown,
    ];

    fn column(name: &str) -> ColumnMeta {
        ColumnMeta {
            name: name.to_string(),
            type_name: "text".to_string(),
            nullable: true,
        }
    }

    fn sample_columns() -> Vec<ColumnMeta> {
        vec![column("id"), column("name"), column("note")]
    }

    fn sample_rows(count: usize) -> Vec<Vec<CellValue>> {
        (0..count)
            .map(|index| {
                let note = if index % 3 == 0 {
                    CellValue::Null
                } else {
                    CellValue::Text(format!("line\n\"{index}\", tab\there\\"))
                };
                vec![
                    CellValue::Integer(index as i64),
                    CellValue::Text(format!("name {index}, \"quoted\"")),
                    note,
                ]
            })
            .collect()
    }

    fn write_in_chunks(
        format: ExportFormat,
        columns: &[ColumnMeta],
        source_table: Option<&(String, String)>,
        rows: &[Vec<CellValue>],
        chunk_size: usize,
    ) -> String {
        let mut writer = ExportWriter::new(format, columns, source_table);
        let mut output = writer.header();
        for chunk in rows.chunks(chunk_size) {
            output.push_str(&writer.rows(chunk).expect("export rows"));
        }
        output.push_str(&writer.footer().expect("export footer"));
        output
    }

    #[test]
    fn chunked_writing_matches_one_shot_output_for_every_format() {
        let columns = sample_columns();
        let rows = sample_rows(2_500);
        let source = ("public".to_string(), "people".to_string());
        for format in ALL_FORMATS {
            for source_table in [None, Some(&source)] {
                let one_shot = write_in_chunks(format, &columns, source_table, &rows, rows.len());
                for chunk_size in [1, 2, 7] {
                    let chunked =
                        write_in_chunks(format, &columns, source_table, &rows, chunk_size);
                    assert_eq!(
                        chunked, one_shot,
                        "{format:?} with chunks of {chunk_size} differs from one-shot output"
                    );
                }
            }
        }
    }

    #[test]
    fn delimited_and_markdown_formats_match_the_copy_formats() {
        let columns = sample_columns();
        let rows = sample_rows(20);
        let row_indices: Vec<usize> = (0..rows.len()).collect();
        let input = CopyInput {
            columns: &columns,
            rows: &rows,
            row_indices: &row_indices,
            column: None,
            source_table: None,
        };
        let pairs = [
            (ExportFormat::Csv, CopyFormat::Csv),
            (ExportFormat::Tsv, CopyFormat::Tsv),
            (ExportFormat::Markdown, CopyFormat::Markdown),
        ];
        for (export_format, copy_format) in pairs {
            let expected = format_rows(copy_format, &input).expect("copy format");
            let exported = write_in_chunks(export_format, &columns, None, &rows, 7);
            assert_eq!(
                exported, expected,
                "{export_format:?} escaping differs from copy"
            );
        }
    }

    #[test]
    fn sql_insert_of_one_statement_matches_the_copy_format() {
        let columns = sample_columns();
        let rows = sample_rows(30);
        let row_indices: Vec<usize> = (0..rows.len()).collect();
        let source = ("public".to_string(), "people".to_string());
        let input = CopyInput {
            columns: &columns,
            rows: &rows,
            row_indices: &row_indices,
            column: None,
            source_table: Some(&source),
        };
        let expected = format_rows(CopyFormat::SqlInsert, &input).expect("copy format");
        let exported = write_in_chunks(ExportFormat::SqlInsert, &columns, Some(&source), &rows, 4);
        assert_eq!(exported, expected);
    }

    #[test]
    fn json_lines_have_one_object_per_row() {
        let columns = sample_columns();
        let rows = sample_rows(3);
        let output = write_in_chunks(ExportFormat::JsonLines, &columns, None, &rows, 2);
        let lines: Vec<&str> = output.lines().collect();
        assert_eq!(lines.len(), 3);
        let first: serde_json::Value = serde_json::from_str(lines[0]).expect("json line");
        assert_eq!(first["id"], serde_json::json!(0));
        assert_eq!(first["name"], serde_json::json!("name 0, \"quoted\""));
        assert_eq!(first["note"], serde_json::Value::Null);
    }

    #[test]
    fn json_array_is_a_valid_array_of_all_rows() {
        let columns = sample_columns();
        let rows = sample_rows(2_500);
        let output = write_in_chunks(ExportFormat::JsonArray, &columns, None, &rows, 7);
        let parsed: serde_json::Value = serde_json::from_str(&output).expect("json array");
        assert_eq!(parsed.as_array().map(Vec::len), Some(2_500));
    }

    #[test]
    fn empty_result_produces_a_valid_empty_json_array() {
        let columns = sample_columns();
        let output = write_in_chunks(ExportFormat::JsonArray, &columns, None, &[], 7);
        let parsed: serde_json::Value = serde_json::from_str(&output).expect("json array");
        assert_eq!(parsed, serde_json::json!([]));
    }

    #[test]
    fn sql_insert_without_source_table_uses_the_placeholder() {
        let columns = sample_columns();
        let rows = sample_rows(2);
        let output = write_in_chunks(ExportFormat::SqlInsert, &columns, None, &rows, 1);
        assert!(output.starts_with("-- replace \"table_name\" with the target table\n"));
        assert!(output.contains("INSERT INTO \"table_name\" (\"id\", \"name\", \"note\")"));
    }

    #[test]
    fn suggested_name_uses_the_table_or_result() {
        let source = ("public".to_string(), "orders".to_string());
        assert_eq!(
            suggested_file_name(Some(&source), ExportFormat::JsonLines),
            "orders.jsonl"
        );
        assert_eq!(
            suggested_file_name(None, ExportFormat::Markdown),
            "result.md"
        );
    }

    #[test]
    fn only_read_statements_are_exportable() {
        assert!(export_refusal("SELECT * FROM users").is_none());
        for sql in [
            "DELETE FROM users",
            "UPDATE users SET name = 'x'",
            "SELECT 1 AS x INTO pgblade_tmp_export",
            "SELECT * FROM users WHERE id = 1 FOR UPDATE",
        ] {
            assert_eq!(
                export_refusal(sql),
                Some(EXPORT_REFUSAL_MESSAGE),
                "{sql} must be refused"
            );
        }
    }

    fn test_profile() -> ConnectionProfile {
        ConnectionProfile {
            id: ConnectionId::new(),
            name: "test".to_string(),
            host: "127.0.0.1".to_string(),
            port: 15432,
            database: "pgblade_test".to_string(),
            username: "pgblade_test".to_string(),
            environment: Environment::Local,
            ssl_mode: SslMode::Disable,
            ssl_root_cert: None,
            read_only_default: false,
            ssh: SshConfig::default(),
        }
    }

    // Skipped rather than failed so unit tests run without the database; the environment
    // variable makes a missing database a failure.
    fn test_session(runtime: &Arc<Runtime>) -> Option<Arc<dyn DatabaseSession>> {
        let driver = PostgresDriver::new(runtime.clone());
        match runtime.block_on(driver.connect(&test_profile(), "pgblade_test")) {
            Ok(session) => Some(Arc::from(session)),
            Err(error) => {
                let required =
                    std::env::var("PGBLADE_REQUIRE_TEST_DB").is_ok_and(|value| !value.is_empty());
                assert!(
                    !required,
                    "test database is required but unreachable: {error:?}. \
                     Start it with: script/pgblade-test-db start"
                );
                eprintln!(
                    "SKIPPING: test database not available. Run: script/pgblade-test-db start"
                );
                None
            }
        }
    }

    fn test_runtime() -> Arc<Runtime> {
        Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime"),
        )
    }

    fn temp_export_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("pgblade-export-{}-{name}.csv", std::process::id()))
    }

    fn big_table_request(path: PathBuf) -> ExportRequest {
        ExportRequest {
            sql: "SELECT * FROM public.big_table ORDER BY id".to_string(),
            format: ExportFormat::Csv,
            source_table: Some(("public".to_string(), "big_table".to_string())),
            path,
        }
    }

    // Runs the export on the runtime, as the panel does, and drains its progress on the test
    // thread. `cancel_after_rows` sets the cancel flag once that many rows are written.
    fn run_export(
        runtime: &Runtime,
        session: Arc<dyn DatabaseSession>,
        request: ExportRequest,
        cancel: &Arc<AtomicBool>,
        cancel_after_rows: Option<u64>,
    ) -> anyhow::Result<ExportOutcome> {
        let (progress, mut receiver) = futures::channel::mpsc::unbounded::<u64>();
        let task = runtime.spawn(export_rows(session, request, Arc::clone(cancel), progress));
        while let Some(rows) = runtime.block_on(receiver.next()) {
            if cancel_after_rows.is_some_and(|limit| rows >= limit) {
                cancel.store(true, Ordering::SeqCst);
            }
        }
        runtime.block_on(task).expect("export task joins")
    }

    #[test]
    fn exports_the_whole_big_table_to_csv() {
        let runtime = test_runtime();
        let Some(session) = test_session(&runtime) else {
            return;
        };
        let path = temp_export_path("big-table");
        let cancel = Arc::new(AtomicBool::new(false));
        let outcome = run_export(
            &runtime,
            session,
            big_table_request(path.clone()),
            &cancel,
            None,
        )
        .expect("export");
        assert_eq!(outcome, ExportOutcome::Written { rows: 200_000 });

        let text = std::fs::read_to_string(&path).expect("exported file");
        std::fs::remove_file(&path).expect("remove export");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 200_001);
        assert_eq!(lines[0], "id,category,value,payload,created_at");
        assert!(
            lines[1].starts_with("1,category_1,"),
            "first row: {}",
            lines[1]
        );
        assert!(
            lines[200_000].starts_with("200000,category_0,"),
            "last row: {}",
            lines[200_000]
        );
    }

    #[test]
    fn cancel_after_first_chunk_deletes_the_file_and_closes_the_cursor() {
        let runtime = test_runtime();
        let Some(session) = test_session(&runtime) else {
            return;
        };
        let path = temp_export_path("cancelled");
        let cancel = Arc::new(AtomicBool::new(false));
        let outcome = run_export(
            &runtime,
            session.clone(),
            big_table_request(path.clone()),
            &cancel,
            Some(EXPORT_CHUNK_ROWS as u64),
        )
        .expect("cancelled export is not an error");
        assert_eq!(outcome, ExportOutcome::Cancelled);
        assert!(!path.exists(), "partial file must be deleted");

        // Unnamed portals, such as the probe's own FETCH, are not cursors; the probe's named
        // cursor is the only one expected.
        let probe = runtime
            .block_on(session.execute_user("SELECT count(*) FROM pg_cursors WHERE name <> ''", 10))
            .expect("the session accepts a new statement after the cancel");
        let ExecutionOutcome::Rows { rows, .. } = probe else {
            panic!("the probe returned no rows");
        };
        assert_eq!(
            rows[0][0],
            CellValue::Integer(1),
            "the export cursor stayed open"
        );
    }

    #[test]
    fn invalid_sql_keeps_an_existing_file_unchanged() {
        let runtime = test_runtime();
        let Some(session) = test_session(&runtime) else {
            return;
        };
        let path = temp_export_path("existing");
        std::fs::write(&path, "keep me").expect("seed existing file");
        let request = ExportRequest {
            sql: "SELECT * FROM pgblade_no_such_table_for_export".to_string(),
            format: ExportFormat::Csv,
            source_table: None,
            path: path.clone(),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let result = run_export(&runtime, session, request, &cancel, None);
        assert!(result.is_err(), "a failing query must fail the export");
        let kept = std::fs::read_to_string(&path).expect("existing file survives");
        std::fs::remove_file(&path).expect("remove seeded file");
        assert_eq!(kept, "keep me");
    }

    #[test]
    fn cancel_after_first_chunk_keeps_a_file_the_user_chose_to_overwrite() {
        let runtime = test_runtime();
        let Some(session) = test_session(&runtime) else {
            return;
        };
        let directory =
            std::env::temp_dir().join(format!("pgblade-export-overwrite-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("create export directory");
        let path = directory.join("chosen.csv");
        std::fs::write(&path, "keep me").expect("seed chosen file");
        let cancel = Arc::new(AtomicBool::new(false));
        let outcome = run_export(
            &runtime,
            session,
            big_table_request(path.clone()),
            &cancel,
            Some(EXPORT_CHUNK_ROWS as u64),
        )
        .expect("cancelled export is not an error");
        assert_eq!(outcome, ExportOutcome::Cancelled);

        let kept = std::fs::read_to_string(&path).expect("chosen file survives the cancel");
        let leftovers: Vec<String> = std::fs::read_dir(&directory)
            .expect("read export directory")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        std::fs::remove_dir_all(&directory).expect("remove export directory");
        assert_eq!(kept, "keep me");
        assert_eq!(leftovers, vec!["chosen.csv".to_string()]);
    }
}
