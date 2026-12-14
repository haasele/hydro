//! Function/arity table for `_curses` window methods the central spec does not model.

use super::*;
use hydro_ir::stdlib;

static SPECS: &[(&str, stdlib::FunctionSpec)] = &[
    (
        "window.addch",
        native_member("window.addch", 1, usize::MAX),
    ),
    (
        "window.addnstr",
        native_member("window.addnstr", 1, usize::MAX),
    ),
    (
        "window.addstr",
        native_member("window.addstr", 1, usize::MAX),
    ),
    (
        "window.attroff",
        native_member("window.attroff", 1, usize::MAX),
    ),
    (
        "window.attron",
        native_member("window.attron", 1, usize::MAX),
    ),
    (
        "window.attrset",
        native_member("window.attrset", 1, usize::MAX),
    ),
    (
        "window.bkgd",
        native_member("window.bkgd", 1, usize::MAX),
    ),
    (
        "window.bkgdset",
        native_member("window.bkgdset", 1, usize::MAX),
    ),
    (
        "window.border",
        native_member("window.border", 1, usize::MAX),
    ),
    (
        "window.box",
        native_member("window.box", 1, usize::MAX),
    ),
    (
        "window.clear",
        native_member("window.clear", 1, usize::MAX),
    ),
    (
        "window.clearok",
        native_member("window.clearok", 1, usize::MAX),
    ),
    (
        "window.clrtobot",
        native_member("window.clrtobot", 1, usize::MAX),
    ),
    (
        "window.clrtoeol",
        native_member("window.clrtoeol", 1, usize::MAX),
    ),
    (
        "window.copywin",
        native_member("window.copywin", 1, usize::MAX),
    ),
    (
        "window.delch",
        native_member("window.delch", 1, usize::MAX),
    ),
    (
        "window.deleteln",
        native_member("window.deleteln", 1, usize::MAX),
    ),
    (
        "window.cursyncup",
        native_member("window.cursyncup", 1, usize::MAX),
    ),
    (
        "window.getbkgd",
        native_member("window.getbkgd", 1, usize::MAX),
    ),
    (
        "window.idcok",
        native_member("window.idcok", 1, usize::MAX),
    ),
    (
        "window.redrawln",
        native_member("window.redrawln", 1, usize::MAX),
    ),
    (
        "window.untouchwin",
        native_member("window.untouchwin", 1, usize::MAX),
    ),
    (
        "window.echochar",
        native_member("window.echochar", 1, usize::MAX),
    ),
    (
        "window.setscrreg",
        native_member("window.setscrreg", 1, usize::MAX),
    ),
    (
        "window.subpad",
        native_member("window.subpad", 1, usize::MAX),
    ),
    (
        "window.touchline",
        native_member("window.touchline", 1, usize::MAX),
    ),
    (
        "window.derwin",
        native_member("window.derwin", 1, usize::MAX),
    ),
    (
        "window.erase",
        native_member("window.erase", 1, usize::MAX),
    ),
    (
        "window.getbegyx",
        native_member("window.getbegyx", 1, usize::MAX),
    ),
    (
        "window.getch",
        native_member("window.getch", 1, usize::MAX),
    ),
    (
        "window.getdelay",
        native_member("window.getdelay", 1, usize::MAX),
    ),
    (
        "window.getkey",
        native_member("window.getkey", 1, usize::MAX),
    ),
    (
        "window.getmaxyx",
        native_member("window.getmaxyx", 1, usize::MAX),
    ),
    (
        "window.getparyx",
        native_member("window.getparyx", 1, usize::MAX),
    ),
    (
        "window.getstr",
        native_member("window.getstr", 1, usize::MAX),
    ),
    (
        "window.getyx",
        native_member("window.getyx", 1, usize::MAX),
    ),
    (
        "window.hline",
        native_member("window.hline", 1, usize::MAX),
    ),
    (
        "window.idlok",
        native_member("window.idlok", 1, usize::MAX),
    ),
    (
        "window.immedok",
        native_member("window.immedok", 1, usize::MAX),
    ),
    (
        "window.inch",
        native_member("window.inch", 1, usize::MAX),
    ),
    (
        "window.insch",
        native_member("window.insch", 1, usize::MAX),
    ),
    (
        "window.insdelln",
        native_member("window.insdelln", 1, usize::MAX),
    ),
    (
        "window.insertln",
        native_member("window.insertln", 1, usize::MAX),
    ),
    (
        "window.insnstr",
        native_member("window.insnstr", 1, usize::MAX),
    ),
    (
        "window.insstr",
        native_member("window.insstr", 1, usize::MAX),
    ),
    (
        "window.instr",
        native_member("window.instr", 1, usize::MAX),
    ),
    (
        "window.is_wintouched",
        native_member("window.is_wintouched", 1, usize::MAX),
    ),
    (
        "window.keypad",
        native_member("window.keypad", 1, usize::MAX),
    ),
    (
        "window.leaveok",
        native_member("window.leaveok", 1, usize::MAX),
    ),
    (
        "window.meta",
        native_member("window.meta", 1, usize::MAX),
    ),
    (
        "window.move",
        native_member("window.move", 1, usize::MAX),
    ),
    (
        "window.is_linetouched",
        native_member("window.is_linetouched", 1, usize::MAX),
    ),
    (
        "window.mvderwin",
        native_member("window.mvderwin", 1, usize::MAX),
    ),
    (
        "window.mvwin",
        native_member("window.mvwin", 1, usize::MAX),
    ),
    (
        "window.nodelay",
        native_member("window.nodelay", 1, usize::MAX),
    ),
    (
        "window.noutrefresh",
        native_member("window.noutrefresh", 1, usize::MAX),
    ),
    (
        "window.notimeout",
        native_member("window.notimeout", 1, usize::MAX),
    ),
    (
        "window.overlay",
        native_member("window.overlay", 1, usize::MAX),
    ),
    (
        "window.overwrite",
        native_member("window.overwrite", 1, usize::MAX),
    ),
    (
        "window.redrawwin",
        native_member("window.redrawwin", 1, usize::MAX),
    ),
    (
        "window.refresh",
        native_member("window.refresh", 1, usize::MAX),
    ),
    (
        "window.resize",
        native_member("window.resize", 1, usize::MAX),
    ),
    (
        "window.scroll",
        native_member("window.scroll", 1, usize::MAX),
    ),
    (
        "window.scrollok",
        native_member("window.scrollok", 1, usize::MAX),
    ),
    (
        "window.standend",
        native_member("window.standend", 1, usize::MAX),
    ),
    (
        "window.standout",
        native_member("window.standout", 1, usize::MAX),
    ),
    (
        "window.subwin",
        native_member("window.subwin", 1, usize::MAX),
    ),
    (
        "window.syncok",
        native_member("window.syncok", 1, usize::MAX),
    ),
    (
        "window.timeout",
        native_member("window.timeout", 1, usize::MAX),
    ),
    (
        "window.touchwin",
        native_member("window.touchwin", 1, usize::MAX),
    ),
    (
        "window.vline",
        native_member("window.vline", 1, usize::MAX),
    ),
    (
        "window.wcursyncup",
        native_member("window.wcursyncup", 1, usize::MAX),
    ),
];

pub(crate) fn function_spec(name: &str) -> Option<&'static stdlib::FunctionSpec> {
    SPECS.iter().find(|(n, _)| *n == name).map(|(_, s)| s)
}
