//! Public-API regression probe: identical source is run against baseline and modified snapshots.
use arad_forge::ui::{
    ThemeId,
    widgets::{CodeEditor, EditorCtx},
};
use cpui::{App, Context, Offscreen, Ui};
struct Harness {
    editor: CodeEditor,
    requests: usize,
    capture: bool,
}
impl App for Harness {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        let ctx = EditorCtx {
            palette: ThemeId::ZedOneLight.editor_palette(&ui.theme()),
            hover: &|_, _, _| None,
            tag_summary: &|_, _| None,
            completions: &|_, _| Vec::new(),
            resolve_path: &|_, _| None,
            lst_entries: None,
            status_note: None,
        };
        let output = self.editor.show(ui, &ctx);
        // Debug exists in both revisions; the old output has no sound action field.
        if self.capture && format!("{output:?}").contains("play_sound: Some(\"BYE\")") {
            self.requests += 1;
        }
    }
}
fn main() {
    let text = "[popup wav]\n`HELLO` `BYE`\n[name] `NO`";
    let mut app = Harness {
        editor: CodeEditor::new(),
        requests: 0,
        capture: false,
    };
    app.editor.set_text(text.into(), false);
    app.editor.show_minimap = false;
    let mut ctx = Context::new(ThemeId::ZedOneLight.cpui_theme(false));
    let mut target = Offscreen::new(800.0, 400.0, 1.0).unwrap();
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    // Find the exact second operand using normal caret hit testing, without private geometry.
    let mut point = None;
    'search: for y in (35..110).step_by(8) {
        for x in (90..230).step_by(8) {
            ctx.input.pointer = Some((x as f32, y as f32));
            ctx.frame(&mut target, &mut app);
            ctx.input.pressed = true;
            ctx.input.down = true;
            ctx.frame(&mut target, &mut app);
            ctx.input.pressed = false;
            ctx.input.down = false;
            ctx.input.released = true;
            ctx.frame(&mut target, &mut app);
            ctx.input.released = false;
            let pos = app.editor.caret();
            if pos.line == 1 && (9..11).contains(&pos.col) {
                point = Some((x as f32, y as f32));
                break 'search;
            }
        }
    }
    let point = point.expect("second sound operand hit");
    println!(
        "INPUT [popup wav] HELLO/BYE second operand; normal click requests={}",
        app.requests
    );
    app.capture = true;
    ctx.input.command = true;
    ctx.input.pointer = Some(point);
    ctx.frame(&mut target, &mut app);
    ctx.input.pressed = true;
    ctx.input.down = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.pressed = false;
    for _ in 0..4 {
        ctx.frame(&mut target, &mut app);
    }
    ctx.input.down = false;
    ctx.input.released = true;
    ctx.frame(&mut target, &mut app);
    println!(
        "CTRL_CLICK requests={} unchanged_text={}",
        app.requests,
        app.editor.text() == text
    );
}
