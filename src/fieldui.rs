//! Drawing the desktop's text boxes. The text, its caret and selection are field.rs; keys
//! get there through `input::type_into`.

use super::*;
pub(super) use crate::input::type_into as press;

/// How a text box looks.
pub(super) struct Look {
    pub size: RasterHeight,
    pub fg: Color,
    /// None: the letters go over what is there.
    pub bg: Option<Color>,
    /// The caret's top, height, width and colour (None: this box isn't being typed in).
    pub caret: Option<(usize, usize, usize, Color)>,
}

const SELECTED: Color = Color(0x2A, 0x5C, 0xB8);

/// Draw `f`'s text at (x, y) in `room` pixels, with its selection and caret. `hidden`:
/// as stars.
pub(super) fn draw(c: &mut framebuffer::Console, (x, y): (usize, usize), room: usize, f: &Field, hidden: bool, look: &Look) {
    let stars = |t: &str| if hidden { "*".repeat(t.chars().count()) } else { String::from(t) };
    let width = |t: &str| framebuffer::text_width(&stars(t), look.size, false);
    let part = f.window(room, width);
    let text = |c: &mut framebuffer::Console, x: usize, t: &str, bg: Option<Color>| match bg {
        Some(b) => c.draw_text_sized(x, y, &stars(t), look.fg, b, look.size, false),
        None => c.draw_text_over(x, y, &stars(t), look.fg, look.size, false),
    };
    let sel = f.selected();
    let (a, b) = (sel.start.clamp(part.start, part.end), sel.end.clamp(part.start, part.end));
    let Some((cy, ch, cw, color)) = look.caret else { return text(c, x, &f[part], look.bg) };
    if a == b {
        text(c, x, &f[part.clone()], look.bg);
    } else {
        wordbar::nowhere();
        let (xa, xb) = (x + width(&f[part.start..a]), x + width(&f[part.start..b]));
        text(c, x, &f[part.start..a], look.bg);
        c.fill_rect(xa, y.saturating_sub(2), xb - xa, look.size.val() + 4, crate::theme::tint(SELECTED));
        text(c, xa, &f[a..b], None);
        text(c, xb, &f[b..part.end], look.bg);
    }
    let at = x + width(&f[part.start..f.at()]);
    if f.takes_words() {
        wordbar::on_screen(f, at, cy, ch);
    }
    // (Between two letters it stands closer to the first.)
    c.fill_rect(at + if f.is_empty() { 0 } else if f.at() == f.len() { 2 } else { 0 }, cy, cw, ch, color);
}
