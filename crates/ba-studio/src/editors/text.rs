use crate::canvas::script;
use crate::editor::{Cx, Editor, Space};
use egui::text::{CCursor, CCursorRange, LayoutJob, TextFormat};
use egui::{Align, Align2, Color32, FontId, Key, ScrollArea, TextBuffer, TextEdit, Ui, pos2};
use serde_json::{Value, json};
use std::ops::Range;
use std::sync::{Arc, LazyLock};

const INFO_REPORTS:&str=r#"
const wm=C.window_manager, revision=wm.reports_revision;
return revision===params.revision?null:{revision,rows:wm.reports};
"#;

struct InfoRow { index:u64, text:String, level:String, selected:bool }

static DOCUMENT: LazyLock<String> = LazyLock::new(|| script(r#"
const t=s.text;
return {name:t?.name, body:t?.as_string(),
    readonly:!!t?.library, cursor:t?[t.current_line_index,t.current_character,t.select_end_line_index,t.select_end_character]:null,
    syntax:s.show_syntax_highlight, lines:s.show_line_numbers, font:s.font_size,
    footer:s.show_region_footer!==false, sidebar:s.show_region_ui===true};
"#));
static MODIFY: LazyLock<String> = LazyLock::new(|| script(r#"
const t=s.text;
if(!t||t.name!==params.name) throw Error('The active text changed before the edit could be applied');
if(params.previous!==undefined) {
    if(t.region_as_string([params.range.slice(0,2),params.range.slice(2)])!==params.previous)
        throw Error('The text changed before the edit could be applied');
    t.select_set(...params.range);
    const result=params.insert?op('text.insert',{text:params.insert}):op('text.delete',{type:'NEXT_CHARACTER'});
    if(![...result].includes('FINISHED')) throw Error('The text edit was cancelled');
}
if(params.cursor)t.select_set(...params.cursor);
return ['FINISHED'];
"#));
static OPTIONS: LazyLock<String> = LazyLock::new(|| script(r#"
if(params.field==='text') s.text=bpy.data.texts.get(params.value);
else Object.assign(s,{[params.field]:params.value});
return ['FINISHED'];
"#));
static CONSOLE: LazyLock<String> = LazyLock::new(|| script(r#"
return {prompt:s.prompt,history:bpy.utils.console_history(s)};
"#));
static EXECUTE: LazyLock<String> = LazyLock::new(|| script(r#"
op('console.history_append',{text:params.command,current_character:[...params.command].length,remove_duplicates:true});
return op('console.execute',{interactive:true});
"#));

pub struct Text {
    space: Space,
    snapshot: Option<u64>,
    name: String,
    source: String,
    cursor: [usize; 4],
    restore_cursor: bool,
    readonly: bool,
    syntax: bool,
    numbers: bool,
    footer: bool,
    sidebar: bool,
    font: f32,
    pending: usize,
    report_cursor: usize,
    error: Option<String>,
    layout: Option<(u32, Color32, bool, Arc<egui::Galley>)>,
    console: String,
    prompt: String,
    commands: Vec<String>,
    history_index: Option<usize>,
    saved_input: String,
    history: Vec<(String, String)>,
    info_rows:Vec<InfoRow>,
    info_revision:Option<u64>,
    info_serial:Option<u64>,
    info_poll:f64,
}

impl Text {
    pub fn new(space: Space) -> Self {
        Self {
            space, snapshot: None, name: String::new(), source: String::new(),
            cursor: [0; 4], restore_cursor: false, readonly: false, syntax: true, numbers: true, footer: true, sidebar: false, font: 14.0,
            pending: 0, report_cursor: 0, error: None, layout: None, console: String::new(),
            prompt: String::new(), commands: Vec::new(), history_index: None, saved_input: String::new(), history: Vec::new(),
            info_rows:Vec::new(),info_revision:None,info_serial:None,info_poll:0.0,
        }
    }

    fn sync(&mut self, cx: &mut Cx<'_>) {
        let tag = format!("Text edit: {}", cx.area);
        let key = format!("studio-text:{}", cx.area);
        let mut rejected = false;
        let reports = &cx.client.reports;
        for (label, result) in &reports[self.report_cursor.min(reports.len())..] {
            if label == &tag {
                self.pending = self.pending.saturating_sub(1);
                if let Err(error) = result {
                    self.error = Some(error.clone());
                    rejected = true;
                }
            } else if label.starts_with("text.") && let Err(error) = result {
                self.error = Some(error.clone());
            }
        }
        self.report_cursor = reports.len();
        if rejected { cx.client.invalidate(&key); }
        if self.pending != 0 { return; }
        let revision = cx.client.revision();
        if !cx.client.query_versioned(&key,&DOCUMENT,json!({"area":cx.area})).is_some_and(|(v,_)|v==revision) {
            return;
        }
        match cx.client.query_serial(&key, &DOCUMENT, json!({"area":cx.area})) {
            Some((serial,Ok(data))) if Some(serial) != self.snapshot => {
                self.snapshot = Some(serial);
                let name = string(&data["name"]);
                let source = string(&data["body"]);
                let cursor = std::array::from_fn(|i| data["cursor"][i].as_u64().unwrap_or_default() as usize);
                if self.name != name || self.source != source {
                    self.source = source.to_owned();
                    self.layout = None;
                    self.restore_cursor = true;
                }
                if self.name != name || self.cursor != cursor { self.restore_cursor = true; }
                self.name = name.to_owned();
                self.cursor = cursor;
                self.readonly = data["readonly"].as_bool().unwrap_or(false);
                self.font = data["font"].as_f64().filter(|n| *n > 0.0).unwrap_or(14.0) as f32;
                self.numbers = data["lines"].as_bool().unwrap_or(true);
                self.syntax = data["syntax"].as_bool().unwrap_or(true);
                self.footer = data["footer"].as_bool().unwrap_or(true);
                self.sidebar = data["sidebar"].as_bool().unwrap_or(false);
            }
            Some((_,Err(error))) => self.error = Some(error.clone()),
            _ => {}
        }
    }

    fn document(&mut self, ui: &mut Ui, cx: &mut Cx<'_>) {
        if self.name.is_empty() {
            ui.centered_and_justified(|ui| ui.label(self.error.as_deref().unwrap_or(if self.snapshot.is_none() { "Loading Text Editor…" } else { "Select an existing text or create a new one." })));
            return;
        }
        if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
        let id = ui.make_persistent_id(("text-document", &self.name));
        if ui.memory(|m| m.has_focus(id)) && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::F)) {
            // The find panel is Blender's, in the sidebar; its field takes the focus.
            option(cx, "show_region_ui", json!(true));
            ui.data_mut(|data| data.insert_temp(egui::Id::new(("studio.focus-filter", cx.area)), true));
        }
        let selected = self.cursor;
        let restore = std::mem::take(&mut self.restore_cursor);
        let syntax = self.syntax;
        let numbers = self.numbers;
        let font = self.font;
        let ink = ui.visuals().text_color();
        let mut buffer = Buffer { text: &mut self.source, old: None, readonly: self.readonly };
        if restore {
            let mut state = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
            state.cursor.set_char_range(Some(CCursorRange::two(
                CCursor::new(offset(buffer.text, selected[0], selected[1])),
                CCursor::new(offset(buffer.text, selected[2], selected[3])),
            )));
            TextEdit::store_state(ui.ctx(), id, state);
        }
        let layout = &mut self.layout;
        let document_height = ui.available_height();
        ScrollArea::both().auto_shrink([false; 2]).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                let mut layouter = |ui: &Ui, buf: &dyn TextBuffer, _: f32| {
                    // The widget can ask again in the same pass after an edit.
                    let same = layout.as_ref().is_some_and(|(f, c, s, g)| *f == font.to_bits() && *c == ink && *s == syntax && g.text() == buf.as_str());
                    if same { return layout.as_ref().unwrap().3.clone(); }
                    let job = highlight(buf.as_str(), font, ink, syntax);
                    let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
                    *layout = Some((font.to_bits(), ink, syntax, galley.clone()));
                    galley
                };
                let gutter = if numbers {
                    let n = buffer.text.bytes().filter(|&b| b == b'\n').count() + 1;
                    let width = FontId::monospace(font).size * 0.62 * n.to_string().len() as f32 + 12.0;
                    let (r, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::hover());
                    Some(r)
                } else { None };
                let out = TextEdit::multiline(&mut buffer).id(id).font(FontId::monospace(font))
                    .code_editor().frame(egui::Frame::NONE).min_size(egui::vec2(0.0, document_height))
                    .desired_width(ui.available_width()).layouter(&mut layouter).show(ui);
                if let Some(gutter) = gutter {
                    let top = ui.clip_rect().top() - out.galley_pos.y;
                    let bottom = ui.clip_rect().bottom() - out.galley_pos.y;
                    let start = out.galley.rows.partition_point(|r| r.rect().bottom() < top);
                    for (line, row) in out.galley.rows.iter().enumerate().skip(start).take_while(|(_, r)| r.pos.y <= bottom) {
                        ui.painter().text(pos2(gutter.right() - 5.0, out.galley_pos.y + row.rect().center().y),
                            Align2::RIGHT_CENTER, line + 1, FontId::monospace(font), ui.visuals().weak_text_color());
                    }
                }
                let range = out.cursor_range;
                if let Some(range) = range {
                    let [a, b] = [range.secondary.index.0, range.primary.index.0].map(|i| location(buffer.text, byte_index(buffer.text, i)));
                    self.cursor = [a[0], a[1], b[0], b[1]];
                    if restore && selected == self.cursor {
                        ui.scroll_to_rect(out.galley.pos_from_cursor(range.primary).translate(out.galley_pos.to_vec2()), Some(Align::Center));
                    }
                }
                if let Some(old) = buffer.old.take() {
                    let change = delta(&old, buffer.text);
                    if let Some((first, end, inserted)) = change {
                        let [a, b] = [location(&old, first), location(&old, end)];
                        self.pending += 1;
                        cx.client.edit(&format!("Text edit: {}", cx.area), &MODIFY,
                            json!({"area":cx.area,"name":self.name,"range":[a[0],a[1],b[0],b[1]],"previous":&old[first..end],"insert":inserted,"cursor":self.cursor}));
                    }
                } else if self.cursor != selected && out.response.has_focus() {
                    self.pending += 1;
                    cx.client.edit(&format!("Text edit: {}", cx.area), &MODIFY, json!({"area":cx.area,"name":self.name,"cursor":self.cursor}));
                }
            });
        });
    }

    fn console(&mut self, ui: &mut Ui, cx: &mut Cx<'_>) {
        let tag=format!("Console execute: {}",cx.area);
        let reports = &cx.client.reports;
        for (label, result) in &reports[self.report_cursor.min(reports.len())..] {
            if label == &tag {
                self.error = result.as_ref().err().cloned();
            }
        }
        self.report_cursor = reports.len();
        let key = format!("studio-console:{}", cx.area);
        match cx.client.query_serial(&key, &CONSOLE, json!({"area":cx.area})) {
            Some((serial,Ok(value))) if Some(serial) != self.snapshot => {
                self.snapshot = Some(serial);
                self.prompt = string(&value["prompt"]).to_owned();
                self.history = list(&value["history"]).map(|line| (string(&line["type"]).to_owned(), string(&line["text"]).to_owned())).collect();
            }
            Some((_,Err(error))) => self.error = Some(error.clone()),
            _ => {}
        }
        if let Some(error) = &self.error { ui.colored_label(ui.visuals().error_fg_color, error); }
        let row = ui.text_style_height(&egui::TextStyle::Monospace);
        let spacing = ui.spacing().item_spacing.y;
        let height = (ui.available_height() - ui.spacing().interact_size.y - spacing).max(0.0);
        let visible_height = (self.history.len() as f32 * (row + spacing) - spacing).clamp(0.0, height);
        let top_padding = height - visible_height;
        ui.add_space((top_padding - spacing).max(0.0));
        ScrollArea::vertical().min_scrolled_height(0.0).max_height(visible_height)
            .stick_to_bottom(true).auto_shrink([false; 2])
            .show_rows(ui, row, self.history.len(), |ui, rows| {
                for (kind, text) in &self.history[rows] {
                    let color = match kind.as_str() {
                        "ERROR" => ui.visuals().error_fg_color,
                        "INPUT" => ui.visuals().selection.stroke.color,
                        _ => ui.visuals().text_color(),
                    };
                    ui.add(egui::Label::new(egui::RichText::new(text).monospace().color(color)).truncate());
                }
            });
        ui.horizontal(|ui| {
            let id = ui.make_persistent_id("console-input");
            let focused = ui.memory(|m| m.has_focus(id));
            let (up, down) = ui.input_mut(|i| if focused {
                (i.consume_key(egui::Modifiers::NONE, Key::ArrowUp), i.consume_key(egui::Modifiers::NONE, Key::ArrowDown))
            } else { (false, false) });
            if up && !self.commands.is_empty() {
                let i = match self.history_index {
                    None => { self.saved_input.clone_from(&self.console); self.commands.len() - 1 }
                    Some(i) => i.saturating_sub(1),
                };
                self.history_index = Some(i); self.console.clone_from(&self.commands[i]);
            } else if down && let Some(i) = self.history_index {
                self.history_index = (i + 1 < self.commands.len()).then_some(i + 1);
                self.console.clone_from(self.history_index.map_or(&self.saved_input, |i| &self.commands[i]));
            }
            ui.monospace(if self.prompt.is_empty() { ">>> " } else { &self.prompt });
            let out = ui.add_sized([ui.available_width(), row], TextEdit::singleline(&mut self.console).id(id).font(egui::TextStyle::Monospace));
            if out.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                let command = std::mem::take(&mut self.console);
                if !command.is_empty() && self.commands.last() != Some(&command) { self.commands.push(command.clone()); }
                self.history_index = None;
                self.saved_input.clear();
                cx.client.edit(&tag, &EXECUTE, json!({"area":cx.area,"command":command}));
                out.request_focus();
            }
        });
    }

    fn info(&mut self, ui: &mut Ui, cx: &mut Cx<'_>) {
        let key=format!("studio-info:{}",cx.area);
        let now=ui.input(|i|i.time);
        let refresh=now>=self.info_poll;
        if refresh {self.info_poll=now+0.4;}
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64((self.info_poll-now).max(0.001)));
        if let Some((serial,answer))=cx.client.poll_query(&key,INFO_REPORTS,json!({"revision":self.info_revision}),refresh)
            && Some(serial)!=self.info_serial {
            self.info_serial=Some(serial);
            match answer {
                Ok(value) if value.is_null()=>self.error=None,
                Ok(value)=>{
                    self.error=None;
                    self.info_revision=value["revision"].as_u64();
                    if let Some(rows)=value["rows"].as_array() {
                        self.info_rows=rows.iter().filter_map(|row|Some(InfoRow {
                            index:row["index"].as_u64()?,text:row["text"].as_str()?.to_owned(),
                            level:row["level"].as_str()?.to_owned(),selected:row["selected"].as_bool()?,
                        })).collect();
                    }
                }
                Err(err)=>self.error=Some(err.clone()),
            }
        }
        if let Some(error)=&self.error {
            ui.colored_label(ui.visuals().error_fg_color,error);
            return;
        }
        if self.info_rows.is_empty() {return;}
        let row = ui.text_style_height(&egui::TextStyle::Monospace);
        ScrollArea::vertical().stick_to_bottom(true).show_rows(ui,row,self.info_rows.len(),|ui,rows| {
            for i in rows {
                let item=&self.info_rows[i];
                let color=match item.level.as_str() {
                    "ERROR"|"ERROR_INVALID_INPUT"|"ERROR_INVALID_CONTEXT"|"ERROR_OUT_OF_MEMORY"=>ui.visuals().error_fg_color,
                    "WARNING"=>ui.visuals().warn_fg_color,
                    "DEBUG"|"OPERATOR"=>ui.visuals().weak_text_color(),
                    _=>ui.visuals().text_color(),
                };
                if ui.selectable_label(item.selected,egui::RichText::new(&item.text).monospace().color(color)).on_hover_text(&item.level).clicked() {
                    let extend=ui.input(|i|i.modifiers.command||i.modifiers.shift);
                    cx.client.op("info.select_pick",json!({"report_index":item.index,"extend":extend}),cx.area);
                    self.info_poll=0.;
                }
            }
        });
        if ui.rect_contains_pointer(ui.max_rect()) && !ui.ctx().egui_wants_keyboard_input() {
            let (copy,delete,all)=ui.input(|i|(i.modifiers.command&&i.key_pressed(Key::C),
                i.key_pressed(Key::Delete)||i.key_pressed(Key::X),i.key_pressed(Key::A)));
            if copy {cx.client.op("info.report_copy",json!({}),cx.area);}
            if delete {cx.client.op("info.report_delete",json!({}),cx.area);self.info_poll=0.;}
            if all {cx.client.op("info.select_all",json!({"action":"TOGGLE"}),cx.area);self.info_poll=0.;}
        }
    }
}

impl Editor for Text {
    fn space(&self) -> Space { self.space }
    fn body(&mut self, ui: &mut Ui, cx: &mut Cx<'_>) {
        match self.space {
            Space::Text => {
                self.sync(cx);
                if self.footer {
                    egui::Panel::bottom(egui::Id::new(("text-footer", cx.area))).resizable(false)
                        .exact_size(crate::theme::HEADER_HEIGHT).show_inside(ui, |ui| {
                            cx.register_region("FOOTER",ui.max_rect());
                            let mut footer=crate::layout_data::Request::header();
                            footer.region="FOOTER";
                            crate::layout_data::draw(ui,cx,footer);
                        });
                }
                if self.sidebar {
                    let width = 160.0_f32.min(ui.available_width() * 0.42);
                    let panel=egui::Panel::right(egui::Id::new(("text-sidebar", cx.area))).resizable(true)
                        .default_size(width).max_size(ui.available_width()*0.75)
                        .show_inside(ui, |ui| {
                            let bounds=ui.max_rect();
                            ui.scope_builder(egui::UiBuilder::new().max_rect(bounds),|ui|{
                                ui.set_clip_rect(ui.clip_rect().intersect(bounds));
                                ScrollArea::both().id_salt(("text-sidebar-scroll",cx.area))
                                    .auto_shrink([false,false])
                                    .show(ui,|ui|crate::layout_data::draw(ui,cx,crate::layout_data::Request::region("UI")));
                            });
                        });
                    cx.register_region("UI",panel.response.rect);
                }
                self.document(ui, cx);
            }
            Space::Console => self.console(ui, cx),
            Space::Info => self.info(ui, cx),
            _ => unreachable!(),
        }
    }
}

fn option(cx: &mut Cx<'_>, field: &str, value: Value) {
    cx.client.edit("Text Editor settings", &OPTIONS, json!({"area":cx.area,"field":field,"value":value}));
}

fn list(v: &Value) -> impl Iterator<Item = &Value> { v.as_array().into_iter().flatten() }
fn string(v: &Value) -> &str { v.as_str().unwrap_or_default() }

struct Buffer<'a> { text: &'a mut String, old: Option<String>, readonly: bool }
impl TextBuffer for Buffer<'_> {
    fn type_id(&self) -> std::any::TypeId { std::any::TypeId::of::<Buffer<'static>>() }
    fn is_mutable(&self) -> bool { !self.readonly }
    fn as_str(&self) -> &str { self.text }
    fn insert_text(&mut self, text: &str, index: egui::epaint::text::CharIndex) -> usize {
        if self.readonly || text.is_empty() { return 0; }
        self.old.get_or_insert_with(|| self.text.clone());
        let at = byte_index(self.text, index.0);
        self.text.insert_str(at, text);
        text.chars().count()
    }
    fn delete_char_range(&mut self, range: Range<egui::epaint::text::CharIndex>) {
        if self.readonly || range.is_empty() { return; }
        let a = byte_index(self.text, range.start.0);
        let b = byte_index(self.text, range.end.0);
        self.old.get_or_insert_with(|| self.text.clone());
        self.text.replace_range(a..b, "");
    }
}

fn byte_index(text: &str, index: usize) -> usize { text.char_indices().nth(index).map_or(text.len(), |(i, _)| i) }
fn offset(text: &str, row: usize, col: usize) -> usize {
    text.split_inclusive('\n').take(row).map(|l| l.chars().count()).sum::<usize>() + col
}
fn location(text: &str, at: usize) -> [usize; 2] {
    let head = &text[..at];
    [head.bytes().filter(|&b| b == b'\n').count(), head.rsplit('\n').next().unwrap_or_default().chars().count()]
}
fn delta<'a>(old: &str, new: &'a str) -> Option<(usize, usize, &'a str)> {
    let mut first = old.bytes().zip(new.bytes()).take_while(|(a,b)| a == b).count();
    if first == old.len() && first == new.len() { return None; }
    while !old.is_char_boundary(first) || !new.is_char_boundary(first) { first -= 1; }
    let mut suffix = old.as_bytes()[first..].iter().rev().zip(new.as_bytes()[first..].iter().rev()).take_while(|(a,b)| a == b).count();
    while !old.is_char_boundary(old.len()-suffix) || !new.is_char_boundary(new.len()-suffix) { suffix -= 1; }
    Some((first, old.len()-suffix, &new[first..new.len()-suffix]))
}

fn highlight(source: &str, size: f32, ink: Color32, syntax: bool) -> LayoutJob {
    let mut job = LayoutJob::default();
    let font_id = FontId::monospace(size);
    let format = |color| TextFormat { font_id: font_id.clone(), color, ..Default::default() };
    if !syntax {
        job.append(source, 0.0, format(ink));
        return job;
    }
    let keyword = Color32::from_rgb(202, 150, 227);
    let literal = Color32::from_rgb(167, 199, 138);
    let number = Color32::from_rgb(228, 168, 109);
    let comment = Color32::from_rgb(143, 159, 144);
    let bytes = source.as_bytes();
    let mut rest = 0;
    let mut i = 0;
    let mut definition = false;
    while i < bytes.len() {
        let start = i;
        let c = bytes[i];
        i += 1;
        let color = if c == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' { i += 1; }
            comment
        } else if c == b'\'' || c == b'"' {
            let triple = bytes.get(i..i + 2) == Some(&[c, c]);
            if triple { i += 2; }
            while i < bytes.len() {
                if bytes[i] == b'\\' { i = (i + 2).min(bytes.len()); }
                else if !triple && bytes[i] == b'\n' { break; }
                else if bytes[i] == c && (!triple || bytes.get(i + 1..i + 3) == Some(&[c,c])) {
                    i += if triple { 3 } else { 1 }; break;
                } else { i += 1; }
            }
            literal
        } else if c.is_ascii_digit() {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_')) { i += 1; }
            number
        } else if c.is_ascii_alphabetic() || c == b'_' || !c.is_ascii() {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || !bytes[i].is_ascii()) { i += 1; }
            let word = &source[start..i];
            if std::mem::replace(&mut definition, matches!(word, "def" | "class")) { Color32::from_rgb(129, 184, 224) }
            else if matches!(word, "False" | "None" | "True" | "and" | "as" | "assert" | "async" | "await" | "break" | "class" | "continue" | "def" | "del" | "elif" | "else" | "except" | "finally" | "for" | "from" | "global" | "if" | "import" | "in" | "is" | "lambda" | "nonlocal" | "not" | "or" | "pass" | "raise" | "return" | "try" | "while" | "with" | "yield") { keyword }
            else { continue; }
        } else { continue; };
        if rest < start { job.append(&source[rest..start], 0.0, format(ink)); }
        job.append(&source[start..i], 0.0, format(color));
        rest = i;
    }
    if rest < source.len() { job.append(&source[rest..], 0.0, format(ink)); }
    job
}
