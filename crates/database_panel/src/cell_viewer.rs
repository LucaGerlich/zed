use std::rc::Rc;

use editor::Editor;
use gpui::{
    App, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, Render, Window, rems,
};
use language::language_settings::SoftWrap;
use ui::prelude::*;
use ui::{Button, ButtonStyle, Label, LabelSize};
use workspace::notifications::NotificationId;
use workspace::{ModalView, Toast, Workspace};

use pgblade_core::result::CellValue;

use crate::data_grid::DataGrid;
use crate::result_panel::ResultPanel;
use crate::table_data_editor::TableDataEditor;

const NULL_LABEL: &str = "NULL";

const HEX_BYTES_PER_LINE: usize = 16;

pub(crate) enum ViewerWrite {
    Text(String),
    Empty,
    Null,
}

pub(crate) type ViewerWriter = Rc<dyn Fn(ViewerWrite, &mut App) -> Result<(), String>>;

pub(crate) struct CellEditing {
    pub(crate) prefill: String,
    pub(crate) write: ViewerWriter,
}

pub(crate) struct CellViewerRequest {
    pub(crate) column_name: String,
    pub(crate) type_name: String,
    pub(crate) value: CellValue,
    pub(crate) editing: Option<CellEditing>,
}

pub(crate) fn grid_cell_request(
    grid: &DataGrid,
    row_index: usize,
    column_index: usize,
) -> Result<CellViewerRequest, String> {
    let column = grid
        .columns()
        .get(column_index)
        .ok_or_else(|| "The column no longer exists".to_string())?;
    let value = grid
        .rows()
        .get(row_index)
        .and_then(|row| row.get(column_index))
        .ok_or_else(|| "The row is no longer loaded".to_string())?;
    Ok(CellViewerRequest {
        column_name: column.name.clone(),
        type_name: column.type_name.clone(),
        value: value.clone(),
        editing: None,
    })
}

/// Re-indents JSON text without reading its numbers into a Rust type, so every scalar keeps its
/// exact text and key order. serde_json only checks validity; invalid text is returned unchanged.
pub(crate) fn pretty_json(raw: &str) -> String {
    if serde_json::from_str::<serde::de::IgnoredAny>(raw).is_err() {
        return raw.to_string();
    }
    let tokens = json_tokens(raw);
    let mut output = String::with_capacity(raw.len() * 2);
    let mut depth = 0usize;
    let mut index = 0;
    while index < tokens.len() {
        let token = tokens[index];
        match token {
            "{" | "[" => {
                output.push_str(token);
                let closer = if token == "{" { "}" } else { "]" };
                if tokens.get(index + 1) == Some(&closer) {
                    output.push_str(closer);
                    index += 2;
                    continue;
                }
                depth += 1;
                push_line(&mut output, depth);
            }
            "}" | "]" => {
                depth = depth.saturating_sub(1);
                push_line(&mut output, depth);
                output.push_str(token);
            }
            "," => {
                output.push(',');
                push_line(&mut output, depth);
            }
            ":" => output.push_str(": "),
            scalar => output.push_str(scalar),
        }
        index += 1;
    }
    output
}

fn push_line(output: &mut String, depth: usize) {
    output.push('\n');
    for _ in 0..depth {
        output.push_str("  ");
    }
}

fn json_tokens(raw: &str) -> Vec<&str> {
    let bytes = raw.as_bytes();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let start = index;
        let byte = bytes[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'"' {
            index += 1;
            let mut escaped = false;
            while index < bytes.len() {
                let current = bytes[index];
                index += 1;
                if escaped {
                    escaped = false;
                } else if current == b'\\' {
                    escaped = true;
                } else if current == b'"' {
                    break;
                }
            }
        } else if is_structural(byte) {
            index += 1;
        } else {
            while index < bytes.len()
                && !bytes[index].is_ascii_whitespace()
                && !is_structural(bytes[index])
                && bytes[index] != b'"'
            {
                index += 1;
            }
        }
        if let Some(token) = raw.get(start..index) {
            tokens.push(token);
        }
    }
    tokens
}

fn is_structural(byte: u8) -> bool {
    matches!(byte, b'{' | b'}' | b'[' | b']' | b',' | b':')
}

/// A classic hex dump: an 8-digit offset, the bytes in hex, then the printable ASCII between bars.
pub(crate) fn hex_dump(bytes: &[u8]) -> String {
    bytes
        .chunks(HEX_BYTES_PER_LINE)
        .enumerate()
        .map(|(line, chunk)| hex_line(line * HEX_BYTES_PER_LINE, chunk))
        .collect::<Vec<_>>()
        .join("\n")
}

fn hex_line(offset: usize, chunk: &[u8]) -> String {
    let mut line = format!("{offset:08x}  ");
    for index in 0..HEX_BYTES_PER_LINE {
        match chunk.get(index) {
            Some(byte) => line.push_str(&format!("{byte:02x}")),
            None => line.push_str("  "),
        }
        line.push(' ');
        if index == 7 {
            line.push(' ');
        }
    }
    line.push_str(" |");
    line.extend(chunk.iter().map(|&byte| printable_or_dot(byte)));
    line.push('|');
    line
}

fn printable_or_dot(byte: u8) -> char {
    if (0x20..=0x7e).contains(&byte) {
        char::from(byte)
    } else {
        '.'
    }
}

pub(crate) fn array_lines(elements: &[CellValue]) -> String {
    elements
        .iter()
        .map(CellValue::display)
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn formatted_text(value: &CellValue, bytes_as_text: bool) -> String {
    match value {
        CellValue::Null => NULL_LABEL.to_string(),
        CellValue::Json(raw) => pretty_json(raw),
        CellValue::Array(elements) => array_lines(elements),
        CellValue::Bytes(bytes) => bytes_text(bytes, bytes_as_text),
        other => other.display(),
    }
}

fn bytes_text(bytes: &[u8], bytes_as_text: bool) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) if bytes_as_text => text.to_string(),
        _ => hex_dump(bytes),
    }
}

pub(crate) fn value_size_label(value: &CellValue) -> Option<String> {
    match value {
        CellValue::Null => None,
        CellValue::Bytes(bytes) => Some(format!("{} bytes", bytes.len())),
        other => Some(format!("{} bytes", other.display().len())),
    }
}

pub(crate) struct CellViewer {
    focus_handle: FocusHandle,
    column_name: String,
    type_name: String,
    value: CellValue,
    writer: Option<ViewerWriter>,
    editor: Entity<Editor>,
    wrap: bool,
    bytes_as_text: bool,
    message: Option<String>,
}

impl CellViewer {
    pub(crate) fn new(
        request: CellViewerRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let CellViewerRequest {
            column_name,
            type_name,
            value,
            editing,
        } = request;
        let (initial, writer) = match editing {
            Some(CellEditing { prefill, write }) => (prefill, Some(write)),
            None => (formatted_text(&value, false), None),
        };
        let editable = writer.is_some();
        let editor = cx.new(|cx| Editor::multi_line(window, cx));
        editor.update(cx, |editor, cx| {
            editor.set_soft_wrap_mode(SoftWrap::EditorWidth, cx);
            editor.set_text(initial.as_str(), window, cx);
            editor.set_read_only(!editable);
        });
        let focus_handle = cx.focus_handle();
        if editable {
            let editor_focus = editor.read(cx).focus_handle(cx);
            window.focus(&editor_focus, cx);
        } else {
            window.focus(&focus_handle, cx);
        }
        Self {
            focus_handle,
            column_name,
            type_name,
            value,
            writer,
            editor,
            wrap: true,
            bytes_as_text: false,
            message: None,
        }
    }

    fn editor_text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }

    #[cfg(test)]
    pub(crate) fn body_text(&self, cx: &App) -> String {
        self.editor_text(cx)
    }

    fn show_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let read_only = self.writer.is_none();
        self.editor.update(cx, |editor, cx| {
            editor.set_read_only(false);
            editor.set_text(text, window, cx);
            editor.set_read_only(read_only);
        });
        cx.notify();
    }

    fn copy(&self, cx: &mut Context<Self>) {
        let text = if self.writer.is_some() {
            self.editor_text(cx)
        } else {
            formatted_text(&self.value, self.bytes_as_text)
        };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn toggle_wrap(&mut self, cx: &mut Context<Self>) {
        self.wrap = !self.wrap;
        let mode = if self.wrap {
            SoftWrap::EditorWidth
        } else {
            SoftWrap::None
        };
        self.editor
            .update(cx, |editor, cx| editor.set_soft_wrap_mode(mode, cx));
        cx.notify();
    }

    fn toggle_bytes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bytes_as_text = !self.bytes_as_text;
        let text = formatted_text(&self.value, self.bytes_as_text);
        self.show_text(&text, window, cx);
    }

    fn write(&mut self, write: ViewerWrite, cx: &mut Context<Self>) {
        let Some(writer) = self.writer.clone() else {
            return;
        };
        match writer(write, cx) {
            Ok(()) => cx.emit(DismissEvent),
            Err(message) => {
                self.message = Some(message);
                cx.notify();
            }
        }
    }

    fn is_bytes(&self) -> bool {
        matches!(self.value, CellValue::Bytes(_))
    }

    fn utf8_is_valid(&self) -> bool {
        match &self.value {
            CellValue::Bytes(bytes) => std::str::from_utf8(bytes).is_ok(),
            _ => false,
        }
    }
}

impl Focusable for CellViewer {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for CellViewer {}

impl ModalView for CellViewer {}

impl Render for CellViewer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editable = self.writer.is_some();
        let header = match value_size_label(&self.value) {
            Some(size) => format!(
                "{} \u{b7} {} \u{b7} {size}",
                self.column_name, self.type_name
            ),
            None => format!("{} \u{b7} {}", self.column_name, self.type_name),
        };
        let show_encoding_toggle = self.is_bytes() && !editable;
        let encoding_label = if self.bytes_as_text {
            "Show as hex"
        } else {
            "Show as UTF-8"
        };
        let encoding_disabled = !self.bytes_as_text && !self.utf8_is_valid();
        let wrap_label = if self.wrap { "Wrap: on" } else { "Wrap: off" };
        let is_null = self.value.is_null();
        let body = if is_null && !editable {
            div().flex_1().child(
                Label::new(NULL_LABEL)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
        } else {
            div().flex_1().overflow_hidden().child(self.editor.clone())
        };

        v_flex()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|_this, event: &KeyDownEvent, _window, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(DismissEvent);
                }
            }))
            .w(rems(56.))
            .h(rems(36.))
            .p_3()
            .gap_2()
            .elevation_3(cx)
            .child(
                Label::new(header)
                    .size(LabelSize::Small)
                    .color(Color::Default),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new("cell-viewer-copy", "Copy")
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click(cx.listener(|this, _, _window, cx| this.copy(cx))),
                    )
                    .child(
                        Button::new("cell-viewer-wrap", wrap_label)
                            .style(ButtonStyle::Subtle)
                            .label_size(LabelSize::XSmall)
                            .on_click(cx.listener(|this, _, _window, cx| this.toggle_wrap(cx))),
                    )
                    .when(show_encoding_toggle, |row| {
                        row.child(
                            Button::new("cell-viewer-encoding", encoding_label)
                                .style(ButtonStyle::Subtle)
                                .label_size(LabelSize::XSmall)
                                .disabled(encoding_disabled)
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.toggle_bytes(window, cx)
                                    }),
                                ),
                        )
                    })
                    .when(editable, |row| {
                        row.child(div().flex_1())
                            .child(
                                Button::new("cell-viewer-empty", "Set empty")
                                    .style(ButtonStyle::Subtle)
                                    .label_size(LabelSize::XSmall)
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.write(ViewerWrite::Empty, cx)
                                    })),
                            )
                            .child(
                                Button::new("cell-viewer-null", "Set NULL")
                                    .style(ButtonStyle::Subtle)
                                    .label_size(LabelSize::XSmall)
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.write(ViewerWrite::Null, cx)
                                    })),
                            )
                            .child(
                                Button::new("cell-viewer-apply", "Apply")
                                    .style(ButtonStyle::Filled)
                                    .label_size(LabelSize::XSmall)
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        let text = this.editor_text(cx);
                                        this.write(ViewerWrite::Text(text), cx)
                                    })),
                            )
                    }),
            )
            .when(editable && is_null, |column| {
                column.child(
                    Label::new("Current value: NULL. The editor is empty; Set empty stores '' and is not NULL.")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .when(editable, |column| {
                column.child(
                    Label::new("Edits are staged, like inline edits. Apply to keep them.")
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            })
            .when_some(self.message.clone(), |column, message| {
                column.child(
                    Label::new(message)
                        .size(LabelSize::XSmall)
                        .color(Color::Error),
                )
            })
            .child(body)
    }
}

pub(crate) fn view_cell(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match focused_cell_request(workspace, window, cx) {
        Ok(request) => {
            workspace.toggle_modal(window, cx, |window, cx| {
                CellViewer::new(request, window, cx)
            });
        }
        Err(message) => {
            workspace.show_toast(
                Toast::new(NotificationId::unique::<CellViewer>(), message),
                cx,
            );
        }
    }
}

/// The request for the cell focus is on: the table data editor when focus is inside it, otherwise
/// the selected cell of the result panel. Focus inside an editor never falls through to the panel.
pub(crate) fn focused_cell_request(
    workspace: &Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Result<CellViewerRequest, String> {
    if let Some(editor) = workspace.active_item_as::<TableDataEditor>(cx)
        && editor
            .read(cx)
            .focus_handle(cx)
            .contains_focused(window, cx)
    {
        return editor.update(cx, |editor, cx| editor.cell_viewer_request(window, cx));
    }
    match workspace.panel::<ResultPanel>(cx) {
        Some(panel) => panel.read(cx).cell_viewer_request(),
        None => Err("Open a query result or a table editor to view a cell".to_string()),
    }
}

#[cfg(test)]
mod tests;
