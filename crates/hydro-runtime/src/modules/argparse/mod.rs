//! `argparse`: argument parsing with CPython-compatible exit behaviour.
//!
//! Supported surface: `ArgumentParser` with the documented constructor
//! parameters, `add_argument` with the standard actions (`store`,
//! `store_true`, `store_false`, `store_const`, `append`, `append_const`,
//! `count`, `help`, `version`, `boolean_optional`), `nargs` (`None`, `?`,
//! `*`, `+` and an exact count), `type`, `choices`, `default`, `required`,
//! `const`, `metavar` and `dest`; argument groups and mutually exclusive
//! groups; subparsers; `set_defaults`; `parse_args`/`parse_known_args`;
//! `error`/`exit`/`print_usage`/`print_help`/`format_usage`/`format_help`;
//! `Namespace`, `HelpFormatter`, `RawTextHelpFormatter`,
//! `RawDescriptionHelpFormatter`, `ArgumentDefaultsHelpFormatter`,
//! `MetavarTypeHelpFormatter`, `SUPPRESS`, `FileType`, `Action` and
//! `BooleanOptionalAction`.
//!
//! Parse errors print the usage block to stderr followed by
//! `prog: error: ...` and raise `SystemExit(2)`; `-h`/`--help` print the help
//! and raise `SystemExit(0)`, as does `--version`. Both exceptions are
//! ordinary catchable `SystemExit` values.
//!
//! An explicit `parse_args([...])` list behaves exactly like CPython; the
//! legacy non-exiting mode used by the runtime unit tests is available only
//! through the internal `_hydro_test_mode` method.

use std::io::Write;

use super::ModuleDef;

use crate::builtins;
use crate::container;
use crate::core::globals;
use crate::exc::{self, ATTRIBUTE_ERROR, RUNTIME_ERROR, TYPE_ERROR, VALUE_ERROR};
use crate::iter;
use crate::methods::KeywordArgs;
use crate::value::{self, ParamMeta, NONE};
use hydro_ir::{MethodKind, ParamKind};

/// `argparse.SUPPRESS`: the sentinel string CPython uses to hide a default or
/// a help entry.
pub(crate) const SUPPRESS: &str = "==SUPPRESS==";

/// Internal attribute marking a namespace as an argparse handle (a group or
/// the subparsers container).
const HANDLE: &str = "__argparse_handle__";
/// Handle attribute: the owning parser value.
const HANDLE_PARSER: &str = "__argparse_parser__";
/// Handle attribute: the group index for `add_argument_group` handles.
const HANDLE_GROUP: &str = "__argparse_group__";
/// Internal attribute marking a namespace as a `FileType` conversion helper.
const FILE_TYPE: &str = "__argparse_file_type__";

/// Argument consumption pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Nargs {
    Single,
    Optional,
    ZeroOrMore,
    OneOrMore,
    Exact(usize),
    Remainder,
    Parser,
}

/// What an argument does with its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActionKind {
    Store,
    StoreTrue,
    StoreFalse,
    StoreConst,
    Append,
    AppendConst,
    Count,
    Help,
    Version,
    BooleanOptional,
}

impl ActionKind {
    /// Actions that consume no command-line value.
    fn takes_no_value(self) -> bool {
        matches!(
            self,
            ActionKind::StoreTrue
                | ActionKind::StoreFalse
                | ActionKind::StoreConst
                | ActionKind::AppendConst
                | ActionKind::Count
                | ActionKind::Help
                | ActionKind::Version
                | ActionKind::BooleanOptional
        )
    }
}

/// Definition of one `add_argument` call.
#[derive(Clone)]
pub(crate) struct ArgSpec {
    /// Source spellings: `["-f", "--flag"]` or `["input"]`.
    pub(crate) flags: Vec<String>,
    /// Negative spellings of a `BooleanOptionalAction` option.
    pub(crate) negative_flags: Vec<String>,
    pub(crate) dest: String,
    pub(crate) positional: bool,
    pub(crate) action: ActionKind,
    /// Conversion function value, or `None`.
    pub(crate) type_fn: i64,
    pub(crate) default: i64,
    /// Value used by `store_const`/`append_const` and by an option with
    /// `nargs="?"` that is present without a value.
    pub(crate) const_value: i64,
    pub(crate) required: bool,
    pub(crate) help: String,
    pub(crate) nargs: Nargs,
    /// Allowed converted values, in declaration order.
    pub(crate) choices: Option<Vec<i64>>,
    pub(crate) metavar: Option<String>,
    /// Tuple form of `metavar` for multi-slot arguments.
    pub(crate) metavar_parts: Option<Vec<String>>,
    /// Group this argument belongs to (display or mutually exclusive group).
    pub(crate) group: usize,
    /// `deprecated=True`: emit a warning when the argument is supplied.
    pub(crate) deprecated: bool,
    /// Version text of a `version` action.
    pub(crate) version: String,
    /// The `argparse.Action` instance `add_argument` returned. CPython keeps
    /// the same object in the parser, so a caller that mutates `action.type`
    /// (or any other field) changes the parser behaviour; conversion reads the
    /// live attribute from this object.
    pub(crate) action_obj: i64,
    /// A user-defined/registered action instance, invoked during parsing with
    /// `(parser, namespace, values, option_string)`.
    pub(crate) custom_action: i64,
}

/// One argument group. Index 0 is the unnamed default group.
#[derive(Clone, Default)]
#[allow(dead_code)] // description is retained for full help rendering.
pub(crate) struct GroupState {
    pub(crate) title: Option<String>,
    pub(crate) description: Option<String>,
    /// Mutually exclusive group: at most one member may be supplied.
    pub(crate) mutex: bool,
    /// Display group containing a mutually exclusive group's arguments.
    pub(crate) parent: usize,
    pub(crate) required: bool,
    /// Indices into `ArgParserState::options`.
    pub(crate) members: Vec<usize>,
}

/// One registered `subparsers.add_parser()` command.
#[derive(Clone)]
pub(crate) struct SubparserEntry {
    pub(crate) name: String,
    pub(crate) aliases: Vec<String>,
    pub(crate) parser: i64,
    pub(crate) help: String,
    pub(crate) deprecated: bool,
}

impl SubparserEntry {
    /// Command spellings in CPython's `_name_parser_map` order.
    fn spellings(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.name).chain(self.aliases.iter())
    }
}

/// Subparser container attached to a parser.
#[derive(Clone)]
pub(crate) struct SubparsersState {
    pub(crate) dest: Option<String>,
    pub(crate) required: bool,
    pub(crate) title: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) metavar: Option<String>,
    /// `help=` of the subparsers action itself.
    pub(crate) help: String,
    /// `prog` prefix inherited by `add_parser()`: the parser's positional-only
    /// usage, like CPython's `add_subparsers` computes it.
    pub(crate) prog: Option<String>,
    /// Commands in declaration order.
    pub(crate) parsers: Vec<SubparserEntry>,
}

impl SubparsersState {
    /// All command names and aliases in declaration order.
    fn choices(&self) -> Vec<String> {
        self.parsers
            .iter()
            .flat_map(|entry| entry.spellings().cloned())
            .collect()
    }

    /// The `{foo,bar}` spelling CPython uses when no `metavar` is set.
    fn choices_metavar(&self) -> String {
        format!("{{{}}}", self.choices().join(","))
    }

    fn find(&self, name: &str) -> Option<&SubparserEntry> {
        self.parsers
            .iter()
            .find(|entry| entry.spellings().any(|spelling| spelling == name))
    }
}

/// State of an `argparse.ArgumentParser`.
pub(crate) struct ArgParserState {
    pub(crate) prog: Option<String>,
    pub(crate) usage: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) epilog: Option<String>,
    pub(crate) formatter_class: i64,
    pub(crate) prefix_chars: String,
    pub(crate) fromfile_prefix_chars: Option<String>,
    pub(crate) argument_default: i64,
    pub(crate) conflict_handler: String,
    pub(crate) add_help: bool,
    pub(crate) allow_abbrev: bool,
    pub(crate) exit_on_error: bool,
    /// CPython 3.14's `suggest_on_error=` constructor keyword. Hydro's
    /// messages do not add "did you mean" hints yet, so the flag is stored for
    /// introspection and repr.
    pub(crate) suggest_on_error: bool,
    /// CPython 3.14's `color=` constructor keyword. When true (and
    /// `_colorize.can_colorize()` allows it) usage and help output carry the
    /// same ANSI styling as CPython's formatter.
    pub(crate) color: bool,
    pub(crate) options: Vec<ArgSpec>,
    pub(crate) groups: Vec<GroupState>,
    pub(crate) subparsers: Option<SubparsersState>,
    pub(crate) defaults: Vec<(String, i64)>,
    /// `ArgumentParser.register(registry_name, value, object)` entries.
    pub(crate) registered: Vec<(String, String, i64)>,
    /// Internal: the legacy non-exiting behaviour used by runtime tests.
    pub(crate) test_mode: bool,
}

impl ArgParserState {
    pub(crate) fn new(prog: Option<String>, description: Option<String>) -> ArgParserState {
        ArgParserState {
            prog,
            usage: None,
            description,
            epilog: None,
            formatter_class: NONE,
            prefix_chars: "-".to_string(),
            fromfile_prefix_chars: None,
            argument_default: NONE,
            conflict_handler: "error".to_string(),
            add_help: true,
            allow_abbrev: true,
            exit_on_error: true,
            suggest_on_error: false,
            color: true,
            options: Vec::new(),
            groups: vec![GroupState::default()],
            subparsers: None,
            defaults: Vec::new(),
            registered: Vec::new(),
            test_mode: false,
        }
    }
}

fn type_error(message: &str) -> i64 {
    exc::raise_with_message(TYPE_ERROR, message)
}

fn value_error(message: &str) -> i64 {
    exc::raise_with_message(VALUE_ERROR, message)
}

fn attribute_error(name: &str) -> i64 {
    exc::raise_with_message(
        ATTRIBUTE_ERROR,
        &format!("'ArgumentParser' object has no attribute '{name}'"),
    )
}

fn tagged_int(n: i64) -> i64 {
    value::encode_int(n).unwrap_or(NONE)
}

fn text_value(text: &str) -> i64 {
    value::str_alloc(text.to_string())
}

/// Keeps a freshly allocated value alive while the remaining arguments are
/// converted (allocations may collect).
fn root_value(roots: i64, value: i64) {
    if let Some(mut items) = value::list_items_mut(roots) {
        items.push(value);
        crate::heap::write_barrier_edge(roots, value);
    }
}

// -------------------------------------------------------------------------
// Native classes and parser-instance plumbing
// -------------------------------------------------------------------------

/// Hidden instance attribute holding the native `ArgParserState` payload.
///
/// `ArgumentParser` is a real class so that `class P(...)` subclassing and
/// `type(parser)` work. The public Python attributes (`prog`, `usage`, ...)
/// live in the instance `__dict__`; the parsed definition stays native and is
/// linked through this NUL-prefixed name, which no Python attribute can spell.
const PARSER_STATE_ATTR: &str = "\u{0}hydro_arg_parser_state";

/// Registry keys for the cached class values.
const PARSER_CLASS_KEY: &str = "argparse.ArgumentParser.class";
const NAMESPACE_CLASS_KEY: &str = "argparse.Namespace.class";

fn self_param() -> ParamMeta {
    ParamMeta {
        name: "self".to_string(),
        kind: ParamKind::Positional,
        default: None,
    }
}

fn method_signature() -> Vec<ParamMeta> {
    vec![
        self_param(),
        ParamMeta {
            name: "args".to_string(),
            kind: ParamKind::VarArg,
            default: None,
        },
        ParamMeta {
            name: "kwargs".to_string(),
            kind: ParamKind::KwArg,
            default: None,
        },
    ]
}

/// Resolves the native parser payload behind either a bare native parser value
/// (the internal representation) or an `ArgumentParser` class instance.
fn parser_state_value(obj: i64) -> Option<i64> {
    if value::as_arg_parser(obj).is_some() {
        return Some(obj);
    }
    let inner = value::instance_attr(obj, PARSER_STATE_ATTR)?;
    value::as_arg_parser(inner).map(|_| inner)
}

fn parser_ref(obj: i64) -> Option<&'static ArgParserState> {
    parser_state_value(obj).and_then(value::as_arg_parser)
}

fn parser_mut(obj: i64) -> Option<value::ContainerGuard<ArgParserState>> {
    parser_state_value(obj).and_then(value::arg_parser_mut)
}

/// Builds a native function with the `(self, *args, **kwargs)` signature used
/// by every `ArgumentParser` method. The generic binder then hands the native
/// entry point the receiver, a list of positional arguments and a keyword
/// dict, matching this module's own argument parsing.
/// The qualified name of a parser method. Native function values require a
/// `&'static str`, so the closed set of method spellings is a match rather
/// than an allocation.
fn parser_member_name(display: &str) -> &'static str {
    match display {
        "add_argument" => "ArgumentParser.add_argument",
        "add_argument_group" => "ArgumentParser.add_argument_group",
        "add_mutually_exclusive_group" => "ArgumentParser.add_mutually_exclusive_group",
        "add_subparsers" => "ArgumentParser.add_subparsers",
        "set_defaults" => "ArgumentParser.set_defaults",
        "get_default" => "ArgumentParser.get_default",
        "parse_args" => "ArgumentParser.parse_args",
        "parse_known_args" => "ArgumentParser.parse_known_args",
        "parse_intermixed_args" => "ArgumentParser.parse_intermixed_args",
        "parse_known_intermixed_args" => "ArgumentParser.parse_known_intermixed_args",
        "print_help" => "ArgumentParser.print_help",
        "print_usage" => "ArgumentParser.print_usage",
        "format_help" => "ArgumentParser.format_help",
        "format_usage" => "ArgumentParser.format_usage",
        "error" => "ArgumentParser.error",
        "exit" => "ArgumentParser.exit",
        "__repr__" => "ArgumentParser.__repr__",
        _ => "ArgumentParser.__init__",
    }
}

fn namespace_member_name(display: &str) -> &'static str {
    match display {
        "__repr__" => "Namespace.__repr__",
        "__eq__" => "Namespace.__eq__",
        "__ne__" => "Namespace.__ne__",
        "__contains__" => "Namespace.__contains__",
        _ => "Namespace.__init__",
    }
}

fn parser_native_method(display: &str, entry: usize) -> i64 {
    let function = value::native_function_new("argparse", parser_member_name(display), usize::MAX);
    value::function_set_signature(function, method_signature());
    value::function_set_full_entry(function, entry);
    function
}

fn parser_native_init(entry: usize) -> i64 {
    let function = value::native_function_new("argparse", "ArgumentParser.__init__", usize::MAX);
    value::function_set_signature(function, method_signature());
    value::function_set_full_entry(function, entry);
    function
}

fn parser_plain_method(display: &str, params: Vec<ParamMeta>, entry: usize) -> i64 {
    let function = value::native_function_new("argparse", parser_member_name(display), usize::MAX);
    value::function_set_signature(function, params);
    value::function_set_full_entry(function, entry);
    function
}

fn parser_entry(name: &str, argv: *const i64) -> i64 {
    // SAFETY: the method binder supplies `(self, varargs_list, kwargs_dict)`
    // for the `(self, *args, **kwargs)` signature above.
    let receiver = unsafe { *argv };
    let mut positionals = unsafe { value::as_list(*argv.add(1)) }
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let mut keywords = Vec::new();
    if let Some(pairs) = unsafe { value::as_dict(*argv.add(2)) } {
        for (key, item) in pairs {
            if let Some(key) = value::as_str(*key) {
                keywords.push((key.to_string(), *item));
            }
        }
    }
    method_kw(
        receiver,
        name,
        &mut positionals,
        &KeywordArgs { items: keywords },
    )
}

/// Creates the cached `argparse.ArgumentParser` class.
fn argument_parser_class() -> i64 {
    if let Some(class) = globals::registry_get(PARSER_CLASS_KEY) {
        return class;
    }
    let mut methods: Vec<(String, i64, MethodKind)> = Vec::new();
    let functions = [
        parser_native_init(parser_init_entry as *const () as usize),
        parser_plain_method(
            "__repr__",
            vec![self_param()],
            parser_repr_entry as *const () as usize,
        ),
    ];
    for (display, entry) in parser_method_entries() {
        methods.push((
            display.to_string(),
            parser_native_method(display, entry),
            MethodKind::Normal,
        ));
    }
    methods.push(("__repr__".to_string(), functions[1], MethodKind::Normal));
    // `object.__str__` is `type(self).__repr__(self)`, so mirror CPython's
    // `str(parser)` output through the same renderer.
    methods.push(("__str__".to_string(), functions[1], MethodKind::Normal));
    // `__init__` is the class constructor slot.
    methods.push(("__init__".to_string(), functions[0], MethodKind::Normal));
    let method_values: Vec<i64> = methods.iter().map(|(_, function, _)| *function).collect();
    let roots = crate::heap::root_values(&method_values);
    let class = value::class_new_full("ArgumentParser".to_string(), NONE, methods, Vec::new());
    let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(PARSER_CLASS_KEY, class);
    crate::heap::release_roots(class_roots);
    crate::heap::release_roots(roots);
    class
}

/// `ArgumentParser` methods that accept arbitrary positional/keyword argument
/// lists and reuse the module's existing `method_kw` dispatch. Function
/// pointers are converted to entry-point integers at run time because
/// pointer-to-integer casts are not permitted in const evaluation.
fn parser_method_entries() -> Vec<(&'static str, usize)> {
    vec![
        (
            "add_argument",
            parser_add_argument_entry as *const () as usize,
        ),
        (
            "add_argument_group",
            parser_add_argument_group_entry as *const () as usize,
        ),
        (
            "add_mutually_exclusive_group",
            parser_add_mutually_exclusive_group_entry as *const () as usize,
        ),
        (
            "add_subparsers",
            parser_add_subparsers_entry as *const () as usize,
        ),
        (
            "set_defaults",
            parser_set_defaults_entry as *const () as usize,
        ),
        ("register", parser_register_entry as *const () as usize),
        (
            "get_default",
            parser_get_default_entry as *const () as usize,
        ),
        ("parse_args", parser_parse_args_entry as *const () as usize),
        (
            "parse_known_args",
            parser_parse_known_args_entry as *const () as usize,
        ),
        (
            "parse_intermixed_args",
            parser_parse_intermixed_args_entry as *const () as usize,
        ),
        (
            "parse_known_intermixed_args",
            parser_parse_known_intermixed_args_entry as *const () as usize,
        ),
        ("print_help", parser_print_help_entry as *const () as usize),
        (
            "print_usage",
            parser_print_usage_entry as *const () as usize,
        ),
        (
            "format_help",
            parser_format_help_entry as *const () as usize,
        ),
        (
            "format_usage",
            parser_format_usage_entry as *const () as usize,
        ),
        ("error", parser_error_entry as *const () as usize),
        ("exit", parser_exit_entry as *const () as usize),
        (
            "_hydro_test_mode",
            parser_test_mode_entry as *const () as usize,
        ),
    ]
}

macro_rules! parser_entries {
    ($(($entry:ident, $name:literal)),* $(,)?) => {
        $(
            extern "C" fn $entry(argv: *const i64) -> i64 {
                parser_entry($name, argv)
            }
        )*
    };
}

parser_entries! {
    (parser_add_argument_entry, "add_argument"),
    (parser_add_argument_group_entry, "add_argument_group"),
    (
        parser_add_mutually_exclusive_group_entry,
        "add_mutually_exclusive_group"
    ),
    (parser_add_subparsers_entry, "add_subparsers"),
    (parser_set_defaults_entry, "set_defaults"),
    (parser_register_entry, "register"),
    (parser_get_default_entry, "get_default"),
    (parser_parse_args_entry, "parse_args"),
    (parser_parse_known_args_entry, "parse_known_args"),
    (parser_parse_intermixed_args_entry, "parse_intermixed_args"),
    (
        parser_parse_known_intermixed_args_entry,
        "parse_known_intermixed_args"
    ),
    (parser_print_help_entry, "print_help"),
    (parser_print_usage_entry, "print_usage"),
    (parser_format_help_entry, "format_help"),
    (parser_format_usage_entry, "format_usage"),
    (parser_error_entry, "error"),
    (parser_exit_entry, "exit"),
    (parser_test_mode_entry, "_hydro_test_mode"),
}

extern "C" fn parser_init_entry(argv: *const i64) -> i64 {
    // SAFETY: `__init__` uses the same binder shape as the other methods.
    let instance = unsafe { *argv };
    let positionals = unsafe { value::as_list(*argv.add(1)) }
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let mut keywords = Vec::new();
    if let Some(pairs) = unsafe { value::as_dict(*argv.add(2)) } {
        for (key, item) in pairs {
            if let Some(key) = value::as_str(*key) {
                keywords.push((key.to_string(), *item));
            }
        }
    }
    init_parser_instance(instance, &positionals, &keywords)
}

extern "C" fn parser_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the signature is `(self)`.
    parser_repr(unsafe { *argv })
}

/// Creates a fresh `ArgumentParser` instance from the full positional
/// constructor slot layout, used by module `call` and internal callers.
fn new_parser_instance(args: &[i64]) -> i64 {
    new_parser(args)
}

/// Binds `ArgumentParser.__init__`'s declared parameters and installs the
/// native parser payload plus CPython's public instance attributes.
fn init_parser_instance(instance: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    const PARAMS: [&str; 15] = [
        "prog",
        "usage",
        "description",
        "epilog",
        "parents",
        "formatter_class",
        "prefix_chars",
        "fromfile_prefix_chars",
        "argument_default",
        "conflict_handler",
        "add_help",
        "allow_abbrev",
        "exit_on_error",
        "suggest_on_error",
        "color",
    ];
    /// CPython's `suggest_on_error` and `color` are keyword-only.
    const POSITIONAL_LIMIT: usize = 13;
    if args.len() > POSITIONAL_LIMIT {
        return type_error(&format!(
            "ArgumentParser.__init__() takes from 1 to {} positional arguments but {} were given",
            POSITIONAL_LIMIT + 1,
            args.len() + 1
        ));
    }
    let mut slots: [Option<i64>; PARAMS.len()] = [None; PARAMS.len()];
    for (index, argument) in args.iter().enumerate() {
        slots[index] = Some(*argument);
    }
    for (name, argument) in keywords {
        let Some(position) = PARAMS.iter().position(|param| *param == name.as_str()) else {
            return type_error(&format!(
                "ArgumentParser.__init__() got an unexpected keyword argument '{name}'"
            ));
        };
        if slots[position].is_some() {
            return type_error(&format!(
                "ArgumentParser.__init__() got multiple values for argument '{name}'"
            ));
        }
        slots[position] = Some(*argument);
    }
    let values: Vec<i64> = slots.iter().map(|slot| slot.unwrap_or(NONE)).collect();
    let state = match build_parser_state(&values) {
        Ok(state) => state,
        Err(error) => return error,
    };
    install_parser_state(instance, state)
}

/// Links a freshly built native definition to its Python instance and
/// publishes the public attributes CPython stores in `__dict__`.
fn install_parser_state(instance: i64, state: ArgParserState) -> i64 {
    let state_value = value::arg_parser_new(state);
    let roots = crate::heap::root_values(&[instance, state_value]);
    value::instance_setattr(instance, PARSER_STATE_ATTR.to_string(), state_value);
    publish_parser_attrs(instance, state_value);
    crate::heap::release_roots(roots);
    NONE
}

/// Mirrors CPython's public `ArgumentParser.__dict__` fields so attribute
/// reads, `vars()` and `repr` observe the constructor arguments.
fn publish_parser_attrs(instance: i64, state_value: i64) {
    let Some(state) = value::as_arg_parser(state_value) else {
        return;
    };
    let roots = crate::heap::root_values(&[instance, state_value]);
    let set = |name: &str, item: i64| {
        value::instance_setattr(instance, name.to_string(), item);
    };
    set(
        "prog",
        state.prog.as_ref().map_or(NONE, |prog| text_value(prog)),
    );
    set(
        "usage",
        state.usage.as_ref().map_or(NONE, |usage| text_value(usage)),
    );
    set(
        "description",
        state
            .description
            .as_ref()
            .map_or(NONE, |description| text_value(description)),
    );
    set(
        "epilog",
        state
            .epilog
            .as_ref()
            .map_or(NONE, |epilog| text_value(epilog)),
    );
    set("formatter_class", state.formatter_class);
    set("prefix_chars", text_value(&state.prefix_chars));
    set(
        "fromfile_prefix_chars",
        state
            .fromfile_prefix_chars
            .as_ref()
            .map_or(NONE, |chars| text_value(chars)),
    );
    set("argument_default", state.argument_default);
    set("conflict_handler", text_value(&state.conflict_handler));
    set("add_help", value::bool_value(state.add_help));
    set("allow_abbrev", value::bool_value(state.allow_abbrev));
    set("exit_on_error", value::bool_value(state.exit_on_error));
    set(
        "suggest_on_error",
        value::bool_value(state.suggest_on_error),
    );
    set("color", value::bool_value(state.color));
    crate::heap::release_roots(roots);
}

/// `ArgumentParser.__repr__`, matching CPython's `_AttributeHolder` format
/// while omitting the internal native payload.
fn parser_repr(instance: i64) -> i64 {
    // CPython's `ArgumentParser._get_kwargs` reprs exactly these fields.
    const FIELDS: [&str; 6] = [
        "prog",
        "usage",
        "description",
        "formatter_class",
        "conflict_handler",
        "add_help",
    ];
    let mut description = String::from("ArgumentParser(");
    for (index, name) in FIELDS.iter().enumerate() {
        if index > 0 {
            description.push_str(", ");
        }
        description.push_str(name);
        description.push('=');
        let item = value::instance_attr(instance, name).unwrap_or(NONE);
        description.push_str(&value::repr(item));
    }
    description.push(')');
    text_value(&description)
}

// -------------------------------------------------------------------------
// Module functions and constants
// -------------------------------------------------------------------------

pub(crate) fn call(function: &str, args: &[i64]) -> i64 {
    match function {
        "ArgumentParser" => new_parser_instance(args),
        "Namespace" => namespace_call(args, &[]),
        "FileType" => file_type(args),
        // `argparse._` is `gettext.gettext` (the identity translation).
        "_" => args.first().copied().unwrap_or(NONE),
        // CPython's action-name helper (`_get_action_name`).
        "_get_action_name" => args
            .first()
            .map_or(NONE, |&argument| get_action_name(argument)),
        "Action.__repr__" => args
            .first()
            .map_or(NONE, |&instance| action_repr_entry(&instance as *const i64)),
        name if name.starts_with("handle.") => {
            let Some((&receiver, rest)) = args.split_first() else {
                return type_error("group method call missing receiver");
            };
            handle_method(receiver, &name["handle.".len()..], rest)
        }
        "Namespace.__eq__" if args.len() == 2 => namespace_eq_entry(args.as_ptr()),
        "Namespace.__ne__" if args.len() == 2 => namespace_ne_entry(args.as_ptr()),
        "Namespace.__contains__" if args.len() == 2 => namespace_contains_entry(args.as_ptr()),
        "Namespace.__repr__" if args.len() == 1 => namespace_repr_entry(args.as_ptr()),
        name if name.starts_with("ArgumentParser.") => {
            let Some((&receiver, rest)) = args.split_first() else {
                return exc::raise_with_message(
                    TYPE_ERROR,
                    "ArgumentParser method called without self",
                );
            };
            method(receiver, &name["ArgumentParser.".len()..], rest)
        }
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'argparse' has no attribute '{function}'"),
        ),
    }
}

/// Keyword-aware module call: only `Namespace(**kwargs)` takes keywords.
pub(crate) fn call_kw(function: &str, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    match function {
        name if name.starts_with("handle.") => {
            let Some((&receiver, rest)) = args.split_first() else {
                return type_error("group method call missing receiver");
            };
            let mut rest = rest.to_vec();
            handle_method_kw(
                receiver,
                &name["handle.".len()..],
                &mut rest,
                &KeywordArgs {
                    items: keywords.to_vec(),
                },
            )
        }
        "ArgumentParser" => {
            let instance = value::instance_new(argument_parser_class());
            let roots = crate::heap::root_values(std::slice::from_ref(&instance));
            let result = init_parser_instance(instance, args, keywords);
            crate::heap::release_roots(roots);
            if exc::pending() {
                result
            } else {
                instance
            }
        }
        "Namespace" => namespace_call(args, keywords),
        "FileType" => {
            let mut slots = [NONE; 4];
            for (index, argument) in args.iter().enumerate().take(4) {
                slots[index] = *argument;
            }
            let names = ["mode", "bufsize", "encoding", "errors"];
            for (name, item) in keywords {
                let Some(index) = names.iter().position(|candidate| *candidate == name) else {
                    return type_error(&format!(
                        "FileType() got an unexpected keyword argument '{name}'"
                    ));
                };
                if slots[index] != NONE {
                    return type_error(&format!(
                        "FileType() got multiple values for argument '{name}'"
                    ));
                }
                slots[index] = *item;
            }
            file_type(&slots)
        }
        _ => type_error(&format!(
            "argparse.{function}() does not accept keyword arguments"
        )),
    }
}

/// `Namespace(**kwargs)`.
fn namespace_call(args: &[i64], keywords: &[(String, i64)]) -> i64 {
    if !args.is_empty() {
        return type_error(&format!(
            "Namespace() takes no positional arguments ({} given)",
            args.len()
        ));
    }
    namespace_instance(keywords)
}

/// Creates the cached `argparse.Namespace` class.
fn namespace_class() -> i64 {
    if let Some(class) = globals::registry_get(NAMESPACE_CLASS_KEY) {
        return class;
    }
    let init = value::native_function_new("argparse", "Namespace.__init__", usize::MAX);
    value::function_set_signature(
        init,
        vec![
            self_param(),
            ParamMeta {
                name: "kwargs".to_string(),
                kind: ParamKind::KwArg,
                default: None,
            },
        ],
    );
    value::function_set_full_entry(init, namespace_init_entry as *const () as usize);
    let mut methods: Vec<(String, i64, MethodKind)> =
        vec![("__init__".to_string(), init, MethodKind::Normal)];
    for (display, params, entry) in [
        (
            "__repr__",
            vec![self_param()],
            namespace_repr_entry as *const () as usize,
        ),
        (
            "__eq__",
            vec![
                self_param(),
                ParamMeta {
                    name: "other".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
            ],
            namespace_eq_entry as *const () as usize,
        ),
        (
            "__ne__",
            vec![
                self_param(),
                ParamMeta {
                    name: "other".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
            ],
            namespace_ne_entry as *const () as usize,
        ),
        (
            "__contains__",
            vec![
                self_param(),
                ParamMeta {
                    name: "key".to_string(),
                    kind: ParamKind::Positional,
                    default: None,
                },
            ],
            namespace_contains_entry as *const () as usize,
        ),
    ] {
        let function =
            value::native_function_new("argparse", namespace_member_name(display), usize::MAX);
        value::function_set_signature(function, params);
        value::function_set_full_entry(function, entry);
        methods.push((display.to_string(), function, MethodKind::Normal));
    }
    if let Some(repr) = methods
        .iter()
        .find(|(name, _, _)| name == "__repr__")
        .map(|(_, function, _)| *function)
    {
        methods.push(("__str__".to_string(), repr, MethodKind::Normal));
    }
    let handle_add = value::native_function_new("argparse", "Namespace.add_argument", usize::MAX);
    value::function_set_signature(handle_add, method_signature());
    value::function_set_full_entry(
        handle_add,
        namespace_add_argument_entry as *const () as usize,
    );
    methods.push(("add_argument".to_string(), handle_add, MethodKind::Normal));
    let roots = crate::heap::root_values(
        &methods
            .iter()
            .map(|(_, function, _)| *function)
            .collect::<Vec<_>>(),
    );
    let class = value::class_new_full("Namespace".to_string(), NONE, methods, Vec::new());
    let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(NAMESPACE_CLASS_KEY, class);
    crate::heap::release_roots(class_roots);
    crate::heap::release_roots(roots);
    class
}

/// Builds a `Namespace` instance holding `pairs` as attributes.
fn namespace_instance(pairs: &[(String, i64)]) -> i64 {
    let class = namespace_class();
    let instance = value::instance_new(class);
    let values: Vec<i64> = pairs.iter().map(|(_, item)| *item).collect();
    let roots = crate::heap::root_values(
        &values
            .iter()
            .copied()
            .chain(std::iter::once(instance))
            .collect::<Vec<_>>(),
    );
    for (name, item) in pairs {
        value::instance_setattr(instance, name.clone(), *item);
    }
    crate::heap::release_roots(roots);
    instance
}

extern "C" fn namespace_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the signature is `(self, **kwargs)`.
    let instance = unsafe { *argv };
    if let Some(pairs) = unsafe { value::as_dict(*argv.add(1)) } {
        let names: Vec<(String, i64)> = pairs
            .iter()
            .filter_map(|(key, item)| value::as_str(*key).map(|name| (name.to_string(), *item)))
            .collect();
        for (name, item) in names {
            value::instance_setattr(instance, name, item);
        }
    }
    NONE
}

fn namespace_attributes(instance: i64) -> Vec<(String, i64)> {
    value::as_instance(instance)
        .map(|state| state.attrs.snapshot())
        .unwrap_or_default()
}

fn namespace_is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|character| character.is_alphanumeric() || character == '_')
}

extern "C" fn namespace_repr_entry(argv: *const i64) -> i64 {
    let instance = unsafe { *argv };
    let mut rendered = String::from("Namespace(");
    let mut first = true;
    let mut star_entries: Vec<(String, i64)> = Vec::new();
    for (name, item) in namespace_attributes(instance) {
        if name.starts_with('\u{0}') {
            continue;
        }
        if namespace_is_identifier(&name) {
            if !first {
                rendered.push_str(", ");
            }
            first = false;
            rendered.push_str(&name);
            rendered.push('=');
            rendered.push_str(&value::repr(item));
        } else {
            star_entries.push((name, item));
        }
    }
    if !star_entries.is_empty() {
        if !first {
            rendered.push_str(", ");
        }
        rendered.push_str("**{");
        for (index, (name, item)) in star_entries.into_iter().enumerate() {
            if index > 0 {
                rendered.push_str(", ");
            }
            rendered.push_str(&value::repr(text_value(&name)));
            rendered.push_str(": ");
            rendered.push_str(&value::repr(item));
        }
        rendered.push('}');
    }
    rendered.push(')');
    text_value(&rendered)
}

fn namespace_equals(left: i64, right: i64) -> Option<bool> {
    let right_class = value::instance_class_value(right)?;
    if !value::is_subclass_of(right_class, namespace_class()) {
        return None;
    }
    let left_attrs = namespace_attributes(left);
    let right_attrs = namespace_attributes(right);
    let visible = |pairs: &[(String, i64)]| {
        pairs
            .iter()
            .filter(|(name, _)| !name.starts_with('\u{0}'))
            .count()
    };
    if visible(&left_attrs) != visible(&right_attrs) {
        return Some(false);
    }
    for (name, item) in &left_attrs {
        if name.starts_with('\u{0}') {
            continue;
        }
        let Some((_, other)) = right_attrs.iter().find(|(key, _)| key == name) else {
            return Some(false);
        };
        if !crate::container::equals(*item, *other) {
            return Some(false);
        }
    }
    Some(true)
}

extern "C" fn namespace_eq_entry(argv: *const i64) -> i64 {
    // SAFETY: the signature is `(self, other)`.
    let left = unsafe { *argv };
    let right = unsafe { *argv.add(1) };
    match namespace_equals(left, right) {
        Some(equal) => value::bool_value(equal),
        None => value::NOT_IMPLEMENTED,
    }
}

extern "C" fn namespace_ne_entry(argv: *const i64) -> i64 {
    let left = unsafe { *argv };
    let right = unsafe { *argv.add(1) };
    match namespace_equals(left, right) {
        Some(equal) => value::bool_value(!equal),
        None => value::NOT_IMPLEMENTED,
    }
}

extern "C" fn namespace_contains_entry(argv: *const i64) -> i64 {
    let instance = unsafe { *argv };
    let key = unsafe { *argv.add(1) };
    let Some(name) = value::as_str(key) else {
        return value::FALSE;
    };
    value::bool_value(
        namespace_attributes(instance)
            .iter()
            .any(|(attribute, _)| attribute.as_str() == name),
    )
}

/// `(filename, lineno)` of the innermost Python caller, used to attribute
/// warnings emitted from native module code (CPython's `stacklevel=2`).
fn caller_location() -> (String, i64) {
    let frame = exc::current_frame();
    if frame == NONE {
        return ("<unknown>".to_string(), 0);
    }
    let mut filename = String::new();
    if let Some(code) = exc::frame_attr(frame, "f_code") {
        let name = crate::core::methods::getattr(code, b"co_filename".as_ptr(), 11);
        if exc::pending() {
            exc::clear();
        } else if let Some(text) = value::as_str(name) {
            filename = text.to_string();
        }
    }
    let line = exc::frame_attr(frame, "f_lineno")
        .and_then(value::as_integer)
        .unwrap_or(0);
    if filename.is_empty() {
        filename = "<unknown>".to_string();
    }
    (filename, line)
}

/// Emits a warning at the Python call site with `warnings.warn_explicit`, so
/// filters and `assertWarns` record the calling filename/line.
fn warn_callsite(message: &str, tag: u32) -> i64 {
    let warnings = crate::modules::module_value_by_name("warnings");
    if warnings == NONE {
        return NONE;
    }
    let function = crate::core::methods::getattr(warnings, b"warn_explicit".as_ptr(), 13);
    if exc::pending() {
        exc::clear();
        return NONE;
    }
    let (filename, lineno) = caller_location();
    let values = [
        text_value(message),
        exc::exception_class(tag),
        text_value(&filename),
        tagged_int(lineno),
    ];
    let roots = crate::heap::root_values(&values);
    let _ = crate::builtins::call(function, values.len(), values.as_ptr());
    crate::heap::release_roots(roots);
    NONE
}

/// `argparse.FileType`: a real class (CPython's `repr(FileType)` is
/// `<class 'argparse.FileType'>`) whose instances are marker namespaces.
fn file_type_class() -> i64 {
    const KEY: &str = "argparse.FileType.class";
    if let Some(class) = globals::registry_get(KEY) {
        return class;
    }
    let new = value::native_function_new("argparse", "FileType.__new__", usize::MAX);
    value::function_set_signature(
        new,
        vec![
            ParamMeta {
                name: "cls".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "mode".to_string(),
                kind: ParamKind::Positional,
                default: Some(NONE),
            },
            ParamMeta {
                name: "bufsize".to_string(),
                kind: ParamKind::Positional,
                default: Some(NONE),
            },
            ParamMeta {
                name: "encoding".to_string(),
                kind: ParamKind::Positional,
                default: Some(NONE),
            },
            ParamMeta {
                name: "errors".to_string(),
                kind: ParamKind::Positional,
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(new, file_type_new_entry as *const () as usize);
    let class = value::class_new_full(
        "FileType".to_string(),
        NONE,
        vec![(
            "__new__".to_string(),
            new,
            hydro_ir::MethodKind::Staticmethod,
        )],
        vec![(
            "__module__".to_string(),
            value::str_alloc("argparse".to_string()),
        )],
    );
    let roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    crate::heap::release_roots(roots);
    class
}

extern "C" fn file_type_new_entry(argv: *const i64) -> i64 {
    // SAFETY: the declared signature is `(cls, mode, bufsize, encoding,
    // errors)`.
    let slots = unsafe { std::slice::from_raw_parts(argv, 5) };
    file_type(&slots[1..])
}

/// `FileType(mode='r', bufsize=-1, encoding=None, errors=None)`.
///
/// The result is a small marker namespace; `parse_args` opens the file with
/// the recorded mode when the argument is converted.
fn file_type(args: &[i64]) -> i64 {
    warn_callsite(
        "FileType is deprecated. Simply open files after parsing arguments.",
        exc::PENDING_DEPRECATION_WARNING,
    );
    let mode = match args.first().copied().unwrap_or(NONE) {
        NONE => "r".to_string(),
        value => match value::as_str(value) {
            Some(mode) => mode.to_string(),
            None => return type_error("FileType() mode must be str"),
        },
    };
    let mut bufsize = tagged_int(-1);
    if let Some(value) = args.get(1).copied() {
        if value != NONE {
            if value::as_integer(value).is_none() {
                return type_error("FileType() bufsize must be an integer");
            }
            bufsize = value;
        }
    }
    let mut encoding = NONE;
    let mut errors = NONE;
    for (slot, name) in [(2usize, "encoding"), (3usize, "errors")] {
        if let Some(argument) = args.get(slot).copied() {
            if argument != NONE && value::as_str(argument).is_none() {
                return type_error(&format!("FileType() {name} must be str or None"));
            }
            if slot == 2 {
                encoding = argument;
            } else {
                errors = argument;
            }
        }
    }
    let mode_value = text_value(&mode);
    value::namespace_new(vec![
        (FILE_TYPE.to_string(), mode_value),
        ("__argparse_file_bufsize__".to_string(), bufsize),
        ("__argparse_file_encoding__".to_string(), encoding),
        ("__argparse_file_errors__".to_string(), errors),
    ])
}

/// Calls a `FileType` marker as a callable: `FileType("r")(path)`.
pub(crate) fn call_file_type_marker(value: i64, argc: usize, argv: *const i64) -> Option<i64> {
    let pairs = value::as_namespace(value)?;
    let (_, mode) = pairs.iter().find(|(name, _)| name.as_str() == FILE_TYPE)?;
    if argc != 1 || argv.is_null() {
        return Some(type_error("FileType() takes exactly one path argument"));
    }
    let path = unsafe { *argv };
    let get = |key: &str, fallback: i64| {
        pairs
            .iter()
            .find(|(name, _)| name.as_str() == key)
            .map(|(_, item)| *item)
            .unwrap_or(fallback)
    };
    let bufsize = get("__argparse_file_bufsize__", tagged_int(-1));
    let encoding = get("__argparse_file_encoding__", NONE);
    let errors = get("__argparse_file_errors__", NONE);
    Some(file_type_open(path, *mode, bufsize, encoding, errors))
}

/// Opens a parsed `FileType` argument through `builtins.open`, so
/// `mock.patch('builtins.open')` (and a Python-level override) observes it.
fn file_type_open(path: i64, mode: i64, bufsize: i64, encoding: i64, errors: i64) -> i64 {
    let values = [path, mode, bufsize, encoding, errors];
    let roots = crate::heap::root_values(&values);
    let result = crate::modules::module_call(
        b"builtins".as_ptr(),
        8,
        b"open".as_ptr(),
        4,
        values.len(),
        values.as_ptr(),
    );
    crate::heap::release_roots(roots);
    result
}

/// Resolves an `argparse` constant.
pub(crate) fn constant(name: &str) -> i64 {
    match name {
        "SUPPRESS" => text_value(SUPPRESS),
        // `argparse.REMAINDER` is the literal string `"..."`, not a sentinel
        // object; the other nargs sentinels are the documented character
        // spellings.
        "REMAINDER" => text_value("..."),
        "PARSER" => text_value("A..."),
        "ONE_OR_MORE" => text_value("+"),
        "OPTIONAL" => text_value("?"),
        "ZERO_OR_MORE" => text_value("*"),
        "FileType" => file_type_class(),
        "ArgumentParser" => argument_parser_class(),
        "Namespace" => namespace_class(),
        "RawTextHelpFormatter"
        | "RawDescriptionHelpFormatter"
        | "ArgumentDefaultsHelpFormatter"
        | "MetavarTypeHelpFormatter"
        | "HelpFormatter"
        | "BooleanOptionalAction" => cached_module_class(name),
        "Action" => action_class(),
        // `argparse._sys` is the `sys` module value (`mock.patch` rewrites
        // `argparse._sys.exit`).
        "_sys" => crate::modules::module_value_by_name("sys"),
        "ArgumentError" => argument_error_class(),
        "ArgumentTypeError" => argument_type_error_class(),
        "__all__" => argparse_all_names(),
        _ => exc::raise_with_message(
            ATTRIBUTE_ERROR,
            &format!("module 'argparse' has no attribute '{name}'"),
        ),
    }
}

/// Identity-stable classes for the help formatters and action base names.
/// CPython treats these as singletons (`parser.formatter_class ==
/// argparse.HelpFormatter`), and tests compare them with `is`.
fn cached_module_class(name: &str) -> i64 {
    let key = format!("argparse.{name}.class");
    if let Some(class) = globals::registry_get(&key) {
        return class;
    }
    if !is_help_formatter_name(name) {
        let class = value::class_new(name.to_string(), NONE, Vec::new());
        let roots = crate::heap::root_values(std::slice::from_ref(&class));
        globals::registry_set(&key, class);
        crate::heap::release_roots(roots);
        return class;
    }
    // A formatter is a real class: CPython constructs it with `prog` and reads
    // the layout parameters from the resulting instance. `HelpFormatter` owns
    // the constructor; the specialized formatters derive from it.
    if name == "HelpFormatter" {
        let init = help_formatter_init();
        let roots = crate::heap::root_values(std::slice::from_ref(&init));
        let class = value::class_new_full(
            name.to_string(),
            NONE,
            vec![("__init__".to_string(), init, MethodKind::Normal)],
            vec![(
                "__module__".to_string(),
                value::str_alloc("argparse".to_string()),
            )],
        );
        let class_roots = crate::heap::root_values(std::slice::from_ref(&class));
        globals::registry_set(&key, class);
        crate::heap::release_roots(class_roots);
        crate::heap::release_roots(roots);
        return class;
    }
    let base = cached_module_class("HelpFormatter");
    let class = value::class_new_full(name.to_string(), base, Vec::new(), Vec::new());
    let roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(&key, class);
    crate::heap::release_roots(roots);
    class
}

/// The public `argparse` help formatters.
fn is_help_formatter_name(name: &str) -> bool {
    matches!(
        name,
        "HelpFormatter"
            | "RawTextHelpFormatter"
            | "RawDescriptionHelpFormatter"
            | "ArgumentDefaultsHelpFormatter"
            | "MetavarTypeHelpFormatter"
    )
}

/// Fallback formatter width when `COLUMNS` is not set.
const DEFAULT_FORMATTER_WIDTH: i64 = 80;

/// CPython's `HelpFormatter` width: `shutil.get_terminal_size().columns - 2`,
/// where `get_terminal_size` honours `$COLUMNS` first.
fn default_formatter_width() -> usize {
    let columns = std::env::var("COLUMNS")
        .ok()
        .and_then(|text| text.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_FORMATTER_WIDTH as usize);
    columns.saturating_sub(2).max(1)
}

/// `HelpFormatter.__init__(prog, indent_increment=2, max_help_position=24,
/// width=None, color=True)`.
///
/// The instance records the layout parameters the way CPython does, so a
/// Python subclass (or a `formatter_class` callable returning a formatter)
/// controls the layout of `format_help`.
fn help_formatter_init() -> i64 {
    let function = value::native_function_new("argparse", "HelpFormatter.__init__", usize::MAX);
    value::function_set_signature(
        function,
        vec![
            self_param(),
            ParamMeta {
                name: "prog".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "indent_increment".to_string(),
                kind: ParamKind::Positional,
                default: Some(tagged_int(2)),
            },
            ParamMeta {
                name: "max_help_position".to_string(),
                kind: ParamKind::Positional,
                default: Some(tagged_int(24)),
            },
            ParamMeta {
                name: "width".to_string(),
                kind: ParamKind::Positional,
                default: Some(NONE),
            },
            ParamMeta {
                name: "color".to_string(),
                kind: ParamKind::Positional,
                default: Some(value::TRUE),
            },
        ],
    );
    value::function_set_full_entry(function, help_formatter_init_entry as *const () as usize);
    function
}

extern "C" fn help_formatter_init_entry(argv: *const i64) -> i64 {
    // SAFETY: signature slots are `(self, prog, indent_increment,
    // max_help_position, width, color)`.
    let instance = unsafe { *argv };
    let indent = unsafe { *argv.add(2) };
    let max_help = unsafe { *argv.add(3) };
    let width = unsafe { *argv.add(4) };
    let Some(indent_increment) = value::as_integer(indent) else {
        return type_error("HelpFormatter() indent_increment must be an integer");
    };
    let Some(max_help_position) = value::as_integer(max_help) else {
        return type_error("HelpFormatter() max_help_position must be an integer");
    };
    let width = if width == NONE {
        default_formatter_width() as i64
    } else {
        let Some(width) = value::as_integer(width) else {
            return type_error("HelpFormatter() width must be an integer or None");
        };
        width
    };
    let indent_increment = indent_increment.max(0);
    // CPython clamps `max_help_position` against the width and indent.
    let max_help_position = max_help_position.min(
        width
            .saturating_sub(20)
            .max(indent_increment.saturating_mul(2)),
    );
    let roots = crate::heap::root_values(std::slice::from_ref(&instance));
    value::instance_setattr(
        instance,
        "_indent_increment".to_string(),
        tagged_int(indent_increment),
    );
    value::instance_setattr(
        instance,
        "_max_help_position".to_string(),
        tagged_int(max_help_position),
    );
    value::instance_setattr(instance, "_width".to_string(), tagged_int(width));
    crate::heap::release_roots(roots);
    NONE
}

// -------------------------------------------------------------------------
// Module classes and private helpers
// -------------------------------------------------------------------------

/// Metaclass of `argparse.ArgumentError`.
///
/// CPython's `ArgumentError.__str__` renders `argument NAME: message`, but the
/// runtime renders an exception payload's message directly (it cannot route
/// `str()` through a Python `__str__` override). The metaclass `__call__`
/// therefore builds the payload with CPython's rendered text and the original
/// `args`, so `str(ArgumentError(None, 'x'))` is `'x'` and
/// `str(ArgumentError(action, 'x'))` is `'argument FLAG: x'`.
fn argument_error_metaclass() -> i64 {
    const KEY: &str = "argparse.ArgumentErrorType";
    if let Some(class) = globals::registry_get(KEY) {
        return class;
    }
    let call = value::native_function_new("argparse", "ArgumentErrorType.__call__", usize::MAX);
    value::function_set_signature(call, method_signature());
    value::function_set_full_entry(call, argument_error_call_entry as *const () as usize);
    // `ABCMeta` is built the same way: a class whose own base is the native
    // `type` builtin spelling.
    let type_builtin = value::builtin_function_new(hydro_ir::Builtin::Type);
    let class = value::class_new_multi(
        "ArgumentErrorType".to_string(),
        vec![type_builtin],
        NONE,
        vec![("__call__".to_string(), call, hydro_ir::MethodKind::Normal)],
        Vec::new(),
    );
    let roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    crate::heap::release_roots(roots);
    class
}

extern "C" fn argument_error_call_entry(argv: *const i64) -> i64 {
    // SAFETY: the metaclass `__call__` signature is `(cls, *args, **kwargs)`.
    let class = unsafe { *argv };
    let mut argument = NONE;
    let mut message = NONE;
    if let Some(items) = unsafe { value::as_list(*argv.add(1)) } {
        argument = items.first().copied().unwrap_or(NONE);
        message = items.get(1).copied().unwrap_or(NONE);
    }
    if let Some(pairs) = unsafe { value::as_dict(*argv.add(2)) } {
        for (key, item) in pairs {
            match value::as_str(*key) {
                Some("argument") => argument = *item,
                Some("message") => message = *item,
                Some(other) => {
                    return type_error(&format!(
                        "ArgumentError() got an unexpected keyword argument '{other}'"
                    ))
                }
                None => {}
            }
        }
    }
    make_argument_error(class, argument, message)
}

/// Builds the `ArgumentError` payload for `(argument, message)`.
fn make_argument_error(class: i64, argument: i64, message: i64) -> i64 {
    let message_text = match value::as_str(message) {
        Some(text) => text.to_string(),
        None => value::to_string(message),
    };
    let name = get_action_name(argument);
    let name_text = value::as_str(name)
        .filter(|name| !name.is_empty() && *name != SUPPRESS)
        .map(str::to_string);
    let rendered = match &name_text {
        Some(name) => format!("argument {name}: {message_text}"),
        None => message_text.clone(),
    };
    let argument_text = value::to_string(argument);
    let plain = exc::exception_value(
        exc::EXCEPTION,
        &rendered,
        vec![argument_text, message_text],
    );
    let Some(data) = value::exception_data(plain) else {
        return plain;
    };
    let instance = value::exc_instance_new(class, data.clone());
    let roots = crate::heap::root_values(&[instance, name, message]);
    value::instance_setattr(instance, "argument_name".to_string(), name);
    value::instance_setattr(instance, "message".to_string(), message);
    crate::heap::release_roots(roots);
    instance
}

/// `argparse.ArgumentError`: an `Exception` subclass carrying
/// `argument_name` and `message`.
pub(crate) fn argument_error_class() -> i64 {
    const KEY: &str = "argparse.ArgumentError";
    if let Some(class) = globals::registry_get(KEY) {
        return class;
    }
    let metaclass = argument_error_metaclass();
    if exc::pending() {
        return NONE;
    }
    let class = value::class_new_multi(
        "ArgumentError".to_string(),
        vec![exc::exception_class(exc::EXCEPTION)],
        metaclass,
        Vec::new(),
        vec![(
            "__module__".to_string(),
            value::str_alloc("argparse".to_string()),
        )],
    );
    let roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    crate::heap::release_roots(roots);
    class
}

/// Cached `argparse.Action` class. CPython's base action stores every
/// constructor keyword and exposes them through its dict; `str()`/`repr()`
/// include the full field list.
fn action_class() -> i64 {
    const KEY: &str = "argparse.Action";
    if let Some(class) = globals::registry_get(KEY) {
        return class;
    }
    let init = value::native_function_new("argparse", "Action.__init__", 12);
    let repr_fn = value::native_function_new("argparse", "Action.__repr__", 1);
    value::function_set_full_entry(repr_fn, action_repr_entry as *const () as usize);
    // CPython's `Action.__call__` raises `NotImplementedError`; a subclass
    // without an override reports exactly that when the action runs.
    let call_fn = value::native_function_new("argparse", "Action.__call__", usize::MAX);
    value::function_set_signature(
        call_fn,
        vec![
            self_param(),
            ParamMeta {
                name: "parser".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "namespace".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "values".to_string(),
                kind: ParamKind::Positional,
                default: None,
            },
            ParamMeta {
                name: "option_string".to_string(),
                kind: ParamKind::Positional,
                default: Some(NONE),
            },
        ],
    );
    value::function_set_full_entry(call_fn, action_call_entry as *const () as usize);
    let mut params = Vec::with_capacity(12);
    let fields = [
        "self",
        "option_strings",
        "dest",
        "nargs",
        "const",
        "default",
        "type",
        "choices",
        "required",
        "help",
        "metavar",
        "deprecated",
    ];
    for name in fields.iter() {
        let default = match *name {
            "required" | "deprecated" => Some(value::FALSE),
            "self" | "option_strings" | "dest" => None,
            _ => Some(NONE),
        };
        params.push(value::ParamMeta {
            name: (*name).to_string(),
            kind: ParamKind::Positional,
            default,
        });
    }
    value::function_set_signature(init, params);
    value::function_set_full_entry(init, action_init_entry as *const () as usize);
    let methods = vec![
        ("__init__".to_string(), init, MethodKind::Normal),
        ("__repr__".to_string(), repr_fn, MethodKind::Normal),
        ("__str__".to_string(), repr_fn, MethodKind::Normal),
        ("__call__".to_string(), call_fn, MethodKind::Normal),
    ];
    let class = value::class_new_full(
        "Action".to_string(),
        NONE,
        methods,
        vec![(
            "__module__".to_string(),
            value::str_alloc("argparse".to_string()),
        )],
    );
    globals::registry_set(KEY, class);
    class
}

extern "C" fn action_init_entry(argv: *const i64) -> i64 {
    // SAFETY: the class binder supplies the 12 declared slots.
    let slots = unsafe { std::slice::from_raw_parts(argv, 12) };
    let instance = slots[0];
    let names = [
        "option_strings",
        "dest",
        "nargs",
        "const",
        "default",
        "type",
        "choices",
        "required",
        "help",
        "metavar",
        "deprecated",
    ];
    for (name, item) in names.iter().zip(&slots[1..]) {
        let _ = crate::core::methods::setattr(instance, name.as_ptr(), name.len(), *item);
        if exc::pending() {
            return NONE;
        }
    }
    NONE
}

extern "C" fn action_call_entry(_argv: *const i64) -> i64 {
    exc::raise_with_message(
        exc::NOT_IMPLEMENTED_ERROR,
        ".__call__() not implemented",
    )
}

extern "C" fn action_repr_entry(argv: *const i64) -> i64 {
    // SAFETY: the method signature is `(self)`.
    let instance = unsafe { *argv };
    let field = |name: &str| {
        value::instance_attr(instance, name)
            .map(value::repr)
            .unwrap_or_else(|| "None".to_string())
    };
    text_value(&format!(
        "Action(option_strings={}, dest={}, nargs={}, const={}, default={}, type={}, choices={}, required={}, help={}, metavar={}, deprecated={})",
        field("option_strings"),
        field("dest"),
        field("nargs"),
        field("const"),
        field("default"),
        field("type"),
        field("choices"),
        field("required"),
        field("help"),
        field("metavar"),
        field("deprecated"),
    ))
}

/// `argparse.ArgumentTypeError`: the `Exception` a `type=` callable raises.
pub(crate) fn argument_type_error_class() -> i64 {
    const KEY: &str = "argparse.ArgumentTypeError";
    if let Some(class) = globals::registry_get(KEY) {
        return class;
    }
    let class = value::class_new_full(
        "ArgumentTypeError".to_string(),
        exc::exception_class(exc::EXCEPTION),
        Vec::new(),
        Vec::new(),
    );
    let roots = crate::heap::root_values(std::slice::from_ref(&class));
    globals::registry_set(KEY, class);
    crate::heap::release_roots(roots);
    class
}

/// `argparse.__all__`, in CPython's order.
fn argparse_all_names() -> i64 {
    const KEY: &str = "argparse.__all__";
    if let Some(list) = globals::registry_get(KEY) {
        return list;
    }
    let names = [
        "ArgumentParser",
        "ArgumentError",
        "ArgumentTypeError",
        "BooleanOptionalAction",
        "FileType",
        "HelpFormatter",
        "ArgumentDefaultsHelpFormatter",
        "RawDescriptionHelpFormatter",
        "RawTextHelpFormatter",
        "MetavarTypeHelpFormatter",
        "Namespace",
        "Action",
        "ONE_OR_MORE",
        "OPTIONAL",
        "PARSER",
        "REMAINDER",
        "SUPPRESS",
        "ZERO_OR_MORE",
    ];
    let values = names.iter().map(|name| text_value(name)).collect();
    let list = value::list_new(values);
    globals::registry_set(KEY, list);
    list
}

/// Reads an attribute, clearing an `AttributeError` so the caller can fall
/// through to the next candidate.
fn try_action_attr(argument: i64, name: &str) -> Option<i64> {
    let item = crate::core::methods::getattr(argument, name.as_ptr(), name.len());
    if exc::pending() {
        if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
            exc::clear();
        }
        return None;
    }
    Some(item)
}

/// `argparse._get_action_name(argument)`: the option strings joined with `/`,
/// else the metavar, else the dest.
pub(crate) fn get_action_name(argument: i64) -> i64 {
    if argument == NONE {
        return NONE;
    }
    if let Some(options) = try_action_attr(argument, "option_strings") {
        if let Some(items) = value::as_list(options) {
            let names: Vec<&str> = items
                .iter()
                .filter_map(|&item| value::as_str(item))
                .collect();
            if !names.is_empty() {
                return text_value(&names.join("/"));
            }
        }
    }
    if let Some(metavar) = try_action_attr(argument, "metavar") {
        if let Some(name) = value::as_str(metavar) {
            if name != SUPPRESS {
                return text_value(name);
            }
        }
    }
    if let Some(dest) = try_action_attr(argument, "dest") {
        if let Some(name) = value::as_str(dest) {
            if name != SUPPRESS {
                return text_value(name);
            }
        }
    }
    NONE
}

// -------------------------------------------------------------------------
// Constructor
// -------------------------------------------------------------------------

fn opt_str(argument: i64, message: &str) -> Result<Option<String>, i64> {
    if argument == NONE {
        return Ok(None);
    }
    match value::as_str(argument) {
        Some(text) => Ok(Some(text.to_string())),
        None => Err(type_error(message)),
    }
}

fn opt_bool(argument: i64, default: bool) -> bool {
    if argument == NONE {
        default
    } else {
        value::truthy(argument)
    }
}

/// `ArgumentParser(prog, usage, description, epilog, parents,
/// formatter_class, prefix_chars, fromfile_prefix_chars, argument_default,
/// conflict_handler, add_help, allow_abbrev, exit_on_error, color)`.
///
/// Every parameter is optional. In particular `usage` defaults to `None`, so
/// both `ArgumentParser()` and `ArgumentParser(usage="...")` are valid and an
/// omitted `usage` keeps the auto-generated usage line.
fn new_parser(args: &[i64]) -> i64 {
    // Internal construction already supplies the full 15-slot layout, so it
    // bypasses `__init__`'s Python-level positional limit.
    let instance = value::instance_new(argument_parser_class());
    let roots = crate::heap::root_values(std::slice::from_ref(&instance));
    let state = match build_parser_state(args) {
        Ok(state) => state,
        Err(error) => {
            crate::heap::release_roots(roots);
            return error;
        }
    };
    let result = install_parser_state(instance, state);
    crate::heap::release_roots(roots);
    if result == NONE && exc::pending() {
        return result;
    }
    instance
}

/// Builds the native definition from the 15 constructor parameter slots.
fn build_parser_state(args: &[i64]) -> Result<ArgParserState, i64> {
    let arg = |index: usize| args.get(index).copied().unwrap_or(NONE);
    let prog = opt_str(arg(0), "prog must be str or None")?;
    let usage = opt_str(arg(1), "usage must be str or None")?;
    let description = opt_str(arg(2), "description must be str or None")?;
    let epilog = opt_str(arg(3), "epilog must be str or None")?;
    let mut prefix_chars = match opt_str(arg(6), "prefix_chars must be str or None") {
        Ok(Some(text)) => text,
        Ok(None) => "-".to_string(),
        Err(err) => return Err(err),
    };
    if prefix_chars.is_empty() {
        return Err(value_error("prefix_chars must not be empty"));
    }
    let fromfile_prefix_chars = opt_str(arg(7), "fromfile_prefix_chars must be str or None")?;
    let conflict_handler = match opt_str(arg(9), "conflict_handler must be str or None") {
        Ok(Some(handler)) => handler,
        Ok(None) => "error".to_string(),
        Err(err) => return Err(err),
    };
    if conflict_handler != "error" && conflict_handler != "resolve" {
        return Err(value_error(&format!(
            "unknown conflict_handler '{conflict_handler}'"
        )));
    }

    // The help action's SUPPRESS default is the only tagged value created
    // here; keep it alive until the parser object owns it.
    let roots = value::list_new(Vec::new());
    let suppress = text_value(SUPPRESS);
    root_value(roots, suppress);

    let mut state = ArgParserState::new(prog.clone(), description);
    state.usage = usage;
    state.epilog = epilog;
    state.formatter_class = if arg(5) == NONE {
        cached_module_class("HelpFormatter")
    } else {
        arg(5)
    };
    state.prefix_chars = std::mem::take(&mut prefix_chars);
    state.fromfile_prefix_chars = fromfile_prefix_chars;
    state.argument_default = arg(8);
    state.conflict_handler = conflict_handler;
    state.add_help = opt_bool(arg(10), true);
    state.allow_abbrev = opt_bool(arg(11), true);
    state.exit_on_error = opt_bool(arg(12), true);
    state.suggest_on_error = opt_bool(arg(13), false);
    state.color = opt_bool(arg(14), true);
    if state.prog.is_none() {
        state.prog = Some(default_prog());
    }

    if state.add_help {
        add_help_action(&mut state, suppress);
    }

    // `parents`: inherit every non-help action and the parser defaults.
    let parents = arg(4);
    if parents != NONE {
        let entries: Vec<i64> = if let Some(items) = value::as_list(parents) {
            items.to_vec()
        } else if let Some(items) = value::as_tuple(parents) {
            items.to_vec()
        } else {
            return Err(type_error(
                "parents must be a list or tuple of ArgumentParser objects",
            ));
        };
        for parent in entries {
            let Some(parent_state) = parser_ref(parent) else {
                return Err(type_error("parents entries must be ArgumentParser objects"));
            };
            // CPython's `_add_container_actions` merges the parent's
            // containers instead of flattening them: the unnamed default
            // groups keep feeding the child's `positional arguments`/
            // `options` sections, a named display group is reused when the
            // child already declares the same title, and a mutually exclusive
            // group is recreated in the child (inside its mapped display
            // group) so the exclusion still applies. `mapped` records where
            // each parent group landed.
            let mut mapped: Vec<usize> = Vec::with_capacity(parent_state.groups.len());
            for (index, group) in parent_state.groups.iter().enumerate() {
                let target = if index == 0 {
                    0
                } else if group.mutex {
                    let display = mapped.get(group.parent).copied().unwrap_or(0);
                    let target = state.groups.len();
                    state.groups.push(GroupState {
                        title: None,
                        description: None,
                        mutex: true,
                        parent: display,
                        required: group.required,
                        members: Vec::new(),
                    });
                    target
                } else {
                    let existing = state
                        .groups
                        .iter()
                        .enumerate()
                        .skip(1)
                        .find(|(_, candidate)| !candidate.mutex && candidate.title == group.title)
                        .map(|(index, _)| index);
                    match existing {
                        Some(index) => index,
                        None => {
                            let target = state.groups.len();
                            state.groups.push(GroupState {
                                title: group.title.clone(),
                                description: group.description.clone(),
                                mutex: false,
                                parent: 0,
                                required: false,
                                members: Vec::new(),
                            });
                            target
                        }
                    }
                };
                mapped.push(target);
            }
            for spec in &parent_state.options {
                if spec.action == ActionKind::Help {
                    continue;
                }
                // CPython only conflicts on option strings; two positionals
                // with the same dest coexist (the later one wins when
                // parsing).
                if !spec.positional {
                    let conflict = state.options.iter().find(|existing| {
                        !existing.positional
                            && existing
                                .flags
                                .iter()
                                .chain(existing.negative_flags.iter())
                                .any(|flag| {
                                    spec.flags.contains(flag)
                                        || spec.negative_flags.contains(flag)
                                })
                    });
                    if let Some(existing) = conflict {
                        let flag = existing
                            .flags
                            .iter()
                            .find(|flag| {
                                spec.flags.contains(*flag)
                                    || spec.negative_flags.contains(*flag)
                            })
                            .cloned()
                            .unwrap_or_default();
                        return Err(raise_argument_error(
                            NONE,
                            &format!("conflicting option string: {flag}"),
                        ));
                    }
                }
                let mut spec = spec.clone();
                spec.group = mapped.get(spec.group).copied().unwrap_or(0);
                if spec.group < state.groups.len() {
                    let index = state.options.len();
                    state.groups[spec.group].members.push(index);
                }
                state.options.push(spec);
            }
            for (dest, default) in &parent_state.defaults {
                upsert(&mut state.defaults, dest, *default);
            }
        }
    }

    Ok(state)
}

/// The default `prog`: the basename of `sys.argv[0]`, like CPython.
fn default_prog() -> String {
    let argv = crate::argv();
    let Some(first) = argv.first() else {
        return "program".to_string();
    };
    let name = std::path::Path::new(first)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| first.clone());
    if name.is_empty() {
        "program".to_string()
    } else {
        name
    }
}

fn add_help_action(state: &mut ArgParserState, default: i64) {
    // CPython prefers `-` for the help option even when it is not the first
    // prefix character, and only falls back to the first one when `-` is not
    // usable at all.
    let prefix = if state.prefix_chars.contains('-') {
        '-'
    } else {
        state.prefix_chars.chars().next().unwrap_or('-')
    };
    let short = format!("{prefix}h");
    let long = format!("{prefix}{prefix}help");
    state.options.push(ArgSpec {
        flags: vec![short, long],
        negative_flags: Vec::new(),
        dest: "help".to_string(),
        positional: false,
        action: ActionKind::Help,
        type_fn: NONE,
        default,
        const_value: NONE,
        required: false,
        help: "show this help message and exit".to_string(),
        nargs: Nargs::Single,
        choices: None,
        metavar: None,
        metavar_parts: None,
        group: 0,
        deprecated: false,
        version: String::new(),
        action_obj: NONE,
        custom_action: NONE,
    });
}

// -------------------------------------------------------------------------
// Method dispatch
// -------------------------------------------------------------------------

/// Whether `obj` is a group or subparsers handle returned by this module.
pub(crate) fn is_handle(obj: i64) -> bool {
    value::as_namespace(obj)
        .is_some_and(|pairs| pairs.iter().any(|(name, _)| name.as_str() == HANDLE))
}

fn handle_attr(obj: i64, name: &str) -> Option<i64> {
    value::as_namespace(obj)?
        .iter()
        .find(|(key, _)| key.as_str() == name)
        .map(|(_, value)| *value)
}

fn handle_parts(obj: i64) -> Option<(i64, usize, String)> {
    if !is_handle(obj) {
        return None;
    }
    let parser = handle_attr(obj, HANDLE_PARSER)?;
    let group = handle_attr(obj, HANDLE_GROUP)
        .and_then(value::as_integer)
        .unwrap_or(0) as usize;
    let kind = handle_attr(obj, HANDLE)
        .and_then(value::as_str)?
        .to_string();
    Some((parser, group, kind))
}

/// Handles `handle.required = value` and other runtime handle attributes.
/// A subparsers handle mirrors `required` into the parser state; every
/// assignment is also recorded on the namespace payload.
pub(crate) fn handle_setattr(obj: i64, name: &str, new_value: i64) -> Option<i64> {
    let (parser, _, kind) = handle_parts(obj)?;
    if kind == "subparsers" && name == "required" {
        if let Some(mut state) = parser_mut(parser) {
            if let Some(subparsers) = state.subparsers.as_mut() {
                subparsers.required = value::truthy(new_value);
            }
        }
    }
    if let Some(mut pairs) = value::namespace_pairs_mut(obj) {
        if let Some((_, slot)) = pairs.pairs.iter_mut().find(|(key, _)| key == name) {
            *slot = new_value;
        } else {
            pairs.pairs.push((name.to_string(), new_value));
        }
    }
    Some(NONE)
}

/// Method dispatch without keywords.
pub(crate) fn method(obj: i64, name: &str, args: &[i64]) -> i64 {
    if parser_ref(obj).is_none() {
        if is_handle(obj) {
            return handle_method(obj, name, args);
        }
        return attribute_error(name);
    }
    match name {
        "add_argument" => add_argument(obj, args, &[], 0),
        "add_argument_group" => add_argument_group(obj, args, &[], 0, false, false),
        "add_mutually_exclusive_group" => add_argument_group(obj, args, &[], 0, true, false),
        "add_subparsers" => add_subparsers(obj, args, &[]),
        "set_defaults" => set_defaults(obj, &[]),
        "register" => register_method(obj, args),
        "get_default" => get_default(obj, args),
        "parse_args" => parse(obj, args, &[], false, false),
        "parse_known_args" => parse(obj, args, &[], true, false),
        "parse_intermixed_args" => parse(obj, args, &[], false, true),
        "parse_known_intermixed_args" => parse(obj, args, &[], true, true),
        "print_help" => print_help_method(obj, args),
        "print_usage" => print_usage_method(obj, args),
        "format_help" => text_value(&format_help(obj)),
        "format_usage" => text_value(&format_usage(obj)),
        "error" => error_method(obj, args),
        "exit" => exit_method(obj, args, &[]),
        "_hydro_test_mode" => set_test_mode(obj),
        _ => attribute_error(name),
    }
}

/// Method dispatch with keywords.
pub(crate) fn method_kw(obj: i64, name: &str, args: &mut [i64], keywords: &KeywordArgs) -> i64 {
    if parser_ref(obj).is_none() {
        if is_handle(obj) {
            return handle_method_kw(obj, name, args, keywords);
        }
        return attribute_error(name);
    }
    match name {
        "add_argument" => add_argument(obj, args, &keywords.items, 0),
        "add_argument_group" => add_argument_group(obj, args, &keywords.items, 0, false, false),
        "add_mutually_exclusive_group" => {
            add_argument_group(obj, args, &keywords.items, 0, true, false)
        }
        "add_subparsers" => add_subparsers(obj, args, &keywords.items),
        "set_defaults" => set_defaults(obj, &keywords.items),
        "register" => register_method(obj, args),
        "get_default" => {
            if let Some((keyword, _)) = keywords.items.first() {
                return type_error(&format!(
                    "ArgumentParser.get_default() got an unexpected keyword argument '{keyword}'"
                ));
            }
            get_default(obj, args)
        }
        "parse_args" => parse(obj, args, &keywords.items, false, false),
        "parse_known_args" => parse(obj, args, &keywords.items, true, false),
        "parse_intermixed_args" => parse(obj, args, &keywords.items, false, true),
        "parse_known_intermixed_args" => parse(obj, args, &keywords.items, true, true),
        "print_help" => print_help_method(obj, args),
        "print_usage" => print_usage_method(obj, args),
        "format_help" | "format_usage" => {
            if let Some((keyword, _)) = keywords.items.first() {
                return type_error(&format!(
                    "ArgumentParser.{name}() got an unexpected keyword argument '{keyword}'"
                ));
            }
            method(obj, name, args)
        }
        "error" => error_method(obj, args),
        "exit" => exit_method(obj, args, &keywords.items),
        "_hydro_test_mode" => set_test_mode(obj),
        _ => {
            if let Some((keyword, _)) = keywords.items.first() {
                return type_error(&format!(
                    "ArgumentParser.{name}() got an unexpected keyword argument '{keyword}'"
                ));
            }
            method(obj, name, args)
        }
    }
}

/// Method dispatch for a group or subparsers handle.
pub(crate) fn handle_method(obj: i64, name: &str, args: &[i64]) -> i64 {
    let Some((parser, group, kind)) = handle_parts(obj) else {
        return attribute_error(name);
    };
    if kind == "subparsers" {
        return match name {
            "add_parser" => add_parser(parser, args, &[]),
            _ => attribute_error(name),
        };
    }
    match name {
        "add_argument" => add_argument(parser, args, &[], group),
        "add_mutually_exclusive_group" => {
            if kind == "mutex" {
                return value_error("mutually exclusive groups cannot be nested");
            }
            add_argument_group(parser, args, &[], group, true, false)
        }
        "set_defaults" => set_defaults(parser, &[]),
        "add_argument_group" => value_error("argument groups cannot be nested"),
        _ => attribute_error(name),
    }
}

/// Keyword variant of [`handle_method`].
pub(crate) fn handle_method_kw(
    obj: i64,
    name: &str,
    args: &mut [i64],
    keywords: &KeywordArgs,
) -> i64 {
    let Some((parser, group, kind)) = handle_parts(obj) else {
        return attribute_error(name);
    };
    if kind == "subparsers" {
        return match name {
            "add_parser" => add_parser(parser, args, &keywords.items),
            _ => attribute_error(name),
        };
    }
    match name {
        "add_argument" => add_argument(parser, args, &keywords.items, group),
        "add_mutually_exclusive_group" => {
            if kind == "mutex" {
                return value_error("mutually exclusive groups cannot be nested");
            }
            add_argument_group(parser, args, &keywords.items, group, true, false)
        }
        "set_defaults" => set_defaults(parser, &keywords.items),
        "add_argument_group" => value_error("argument groups cannot be nested"),
        _ => attribute_error(name),
    }
}

extern "C" fn namespace_add_argument_entry(argv: *const i64) -> i64 {
    namespace_handle_entry("add_argument", argv)
}

extern "C" fn namespace_add_argument_group_entry(argv: *const i64) -> i64 {
    namespace_handle_entry("add_argument_group", argv)
}

extern "C" fn namespace_add_mutually_exclusive_group_entry(argv: *const i64) -> i64 {
    namespace_handle_entry("add_mutually_exclusive_group", argv)
}

extern "C" fn namespace_add_parser_entry(argv: *const i64) -> i64 {
    namespace_handle_entry("add_parser", argv)
}

/// Shared trampoline for the group/subparsers handle methods.
fn namespace_handle_entry(name: &str, argv: *const i64) -> i64 {
    // SAFETY: the method signature is `(self, *args, **kwargs)`.
    let receiver = unsafe { *argv };
    let mut positionals = unsafe { value::as_list(*argv.add(1)) }
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let mut keywords = Vec::new();
    if let Some(pairs) = unsafe { value::as_dict(*argv.add(2)) } {
        for (key, item) in pairs {
            if let Some(key) = value::as_str(*key) {
                keywords.push((key.to_string(), *item));
            }
        }
    }
    handle_method_kw(
        receiver,
        name,
        &mut positionals,
        &KeywordArgs { items: keywords },
    )
}

fn set_test_mode(parser: i64) -> i64 {
    if let Some(mut state) = parser_mut(parser) {
        state.test_mode = true;
    }
    NONE
}

// -------------------------------------------------------------------------
// add_argument and related definitions
// -------------------------------------------------------------------------

/// Normalises flags to a dest name: long option first, leading dashes
/// stripped, `-` replaced by `_`.
fn dest_for(flags: &[String], prefixes: &str) -> String {
    let source = flags
        .iter()
        .find(|flag| is_long_flag(flag, prefixes))
        .or_else(|| flags.first())
        .map(String::as_str)
        .unwrap_or("");
    source
        .trim_start_matches(|c: char| prefixes.contains(c))
        .replace('-', "_")
}

fn is_long_flag(flag: &str, prefixes: &str) -> bool {
    let mut chars = flag.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    prefixes.contains(first) && chars.next() == Some(first)
}

fn starts_with_prefix(text: &str, prefixes: &str) -> bool {
    text.chars()
        .next()
        .is_some_and(|first| prefixes.contains(first))
}

/// Whether a value can be called (`callable()`): the check CPython performs on
/// `action` before instantiating it.
fn is_callable(value: i64) -> bool {
    value::as_function(value).is_some()
        || value::as_class(value).is_some()
        || value::as_ext_function(value).is_some()
        || crate::modules::extension::ext_object_is_callable(value)
        || value::as_instance(value)
            .is_some_and(|state| value::class_lookup(state.class, "__call__").is_some())
}

/// Whether `value` is `argparse.BooleanOptionalAction` (the class object is a
/// documented `action=` value). The class uses a dedicated native
/// implementation instead of the generic custom-action path.
fn is_boolean_optional_class(value: i64) -> bool {
    if value::as_class(value).is_none() {
        return false;
    }
    if value::class_display_name(value) != Some("BooleanOptionalAction") {
        return false;
    }
    // Only the module's own class, not an unrelated user class of the same
    // name: the cached class is the `argparse` module constant. Check the
    // identity first: native classes carry no `__module__` attribute, so the
    // attribute read below would otherwise reject the module's own class.
    if value == cached_module_class("BooleanOptionalAction") {
        return true;
    }
    let module = crate::core::methods::getattr(value, b"__module__".as_ptr(), 10);
    if exc::pending() {
        exc::clear();
        return false;
    }
    value::as_str(module) == Some("argparse")
}

/// CPython's `getattr(action.type, '__name__', repr(action.type))` spelling
/// used by the invalid-value message.
fn type_display_name(value: i64) -> String {
    if let Some(function) = value::as_function(value) {
        return function.name.clone();
    }
    let name = crate::core::methods::getattr(value, b"__name__".as_ptr(), 8);
    if exc::pending() {
        exc::clear();
    } else if let Some(text) = value::as_str(name) {
        return text.to_string();
    }
    value::repr(value)
}

/// CPython's action-class spelling for `TypeError` messages.
fn action_class_display(action: ActionKind) -> &'static str {
    match action {
        ActionKind::Store => "_StoreAction",
        ActionKind::StoreTrue => "_StoreTrueAction",
        ActionKind::StoreFalse => "_StoreFalseAction",
        ActionKind::StoreConst => "_StoreConstAction",
        ActionKind::Append => "_AppendAction",
        ActionKind::AppendConst => "_AppendConstAction",
        ActionKind::Count => "_CountAction",
        ActionKind::Help => "_HelpAction",
        ActionKind::Version => "_VersionAction",
        ActionKind::BooleanOptional => "BooleanOptionalAction",
    }
}

/// Resolves `action=` to a built-in [`ActionKind`] or, for a user-defined or
/// registered class, the class value that must be instantiated.
fn action_from_value(
    parser: i64,
    value: i64,
) -> Result<(Option<ActionKind>, i64), i64> {
    if value == NONE {
        return Ok((None, NONE));
    }
    let Some(name) = value::as_str(value) else {
        if is_boolean_optional_class(value) {
            return Ok((Some(ActionKind::BooleanOptional), NONE));
        }
        if is_callable(value) {
            return Ok((Some(ActionKind::Store), value));
        }
        return Err(value_error(&format!(
            "unknown action {}",
            value::repr(value)
        )));
    };
    let action = match name {
        "store" => ActionKind::Store,
        "store_true" => ActionKind::StoreTrue,
        "store_false" => ActionKind::StoreFalse,
        "store_const" => ActionKind::StoreConst,
        "append" => ActionKind::Append,
        // `extend` shares the value-list shape; full element-wise extension
        // is handled by the append path until the action is split.
        "extend" => ActionKind::Append,
        "append_const" => ActionKind::AppendConst,
        "count" => ActionKind::Count,
        "help" => ActionKind::Help,
        "version" => ActionKind::Version,
        "BooleanOptionalAction" | "boolean_optional" => ActionKind::BooleanOptional,
        "parsers" => {
            return Err(type_error(
                "add_argument() action='parsers' requires parser parameters",
            ))
        }
        _ => {
            // `parser.register('action', name, cls)` supplies custom actions.
            let resolved = parser_ref(parser).and_then(|state| {
                state
                    .registered
                    .iter()
                    .rev()
                    .find(|(kind, registered, _)| kind == "action" && registered == name)
                    .map(|(_, _, item)| *item)
            });
            return match resolved {
                Some(class) if is_callable(class) => Ok((Some(ActionKind::Store), class)),
                Some(_) | None => Err(value_error(&format!("unknown action {name:?}"))),
            };
        }
    };
    Ok((Some(action), NONE))
}

fn nargs_from_value(value: i64) -> Result<Nargs, i64> {
    if value == NONE {
        return Ok(Nargs::Single);
    }
    if let Some(count) = value::as_integer(value) {
        if count < 0 {
            return Err(value_error("nargs must not be negative"));
        }
        return Ok(Nargs::Exact(count as usize));
    }
    let Some(text) = value::as_str(value) else {
        return Err(type_error("add_argument() nargs must be str, int or None"));
    };
    match text {
        "?" => Ok(Nargs::Optional),
        "*" => Ok(Nargs::ZeroOrMore),
        "+" => Ok(Nargs::OneOrMore),
        "..." => Ok(Nargs::Remainder),
        "A..." => Ok(Nargs::Parser),
        other => match other.parse::<usize>() {
            Ok(count) => Ok(Nargs::Exact(count)),
            Err(_) => Err(value_error("invalid nargs value")),
        },
    }
}

/// Whether `value` is the marker namespace returned by `FileType(...)`.
fn is_file_type_marker(value: i64) -> bool {
    value::as_namespace(value)
        .is_some_and(|pairs| pairs.iter().any(|(name, _)| name.as_str() == FILE_TYPE))
}

fn choices_from_value(value: i64) -> Result<Option<Vec<i64>>, i64> {
    if value == NONE {
        return Ok(None);
    }
    if let Some(items) = value::as_list(value) {
        return Ok(Some(items.to_vec()));
    }
    if let Some(items) = value::as_tuple(value) {
        return Ok(Some(items.to_vec()));
    }
    if let Some(items) = value::as_dict(value) {
        return Ok(Some(items.iter().map(|(key, _)| *key).collect()));
    }
    // CPython accepts any container: an enum class, range, set, generator-
    // backed view, or a user iterable. Materialise it once so repeated
    // membership checks do not re-run side effects.
    let iterator = iter::iter_new(value);
    if exc::pending() {
        exc::clear();
        return Err(type_error(
            "add_argument() choices must be an iterable container",
        ));
    }
    let mut items = Vec::new();
    loop {
        let mut item = NONE;
        let status = iter::iter_next(iterator, &mut item);
        if exc::pending() {
            return Err(NONE);
        }
        if status == 0 {
            break;
        }
        items.push(item);
    }
    Ok(Some(items))
}

/// Validates the `%(name)s` substitutions argparse accepts in `help=` and
/// subparser help text. CPython expands the string through `%` and re-raises
/// every failure as `ValueError('badly formed help string')` chained to the
/// original error, which the tests inspect through `__context__`.
fn check_help(text: &str) -> Result<(), i64> {
    let Some((tag, message)) = help_format_error(text) else {
        return Ok(());
    };
    // Build the failure the way `%` formatting would, then chain the public
    // ValueError to it via `raise ... from exc`. Raising only publishes the
    // exception as the pending error and returns `None`, so read the pending
    // value before clearing it.
    exc::raise_with_message(tag, &message);
    let underlying = exc::pending_value();
    let roots = crate::heap::root_values(&[underlying]);
    exc::clear();
    exc::raise_with_message(VALUE_ERROR, "badly formed help string");
    let bad = exc::pending_value();
    exc::raise_injected(bad, Some(underlying));
    crate::heap::release_roots(roots);
    Err(NONE)
}

/// The error CPython's `%` expansion would raise for `text`, if any.
fn help_format_error(text: &str) -> Option<(u32, String)> {
    const KEYS: [&str; 7] = [
        "prog", "default", "type", "choices", "const", "dest", "metavar",
    ];
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            index += 1;
            continue;
        }
        index += 1;
        if index >= bytes.len() {
            return Some((VALUE_ERROR, "incomplete format".to_string()));
        }
        if bytes[index] == b'%' {
            index += 1;
            continue;
        }
        if bytes[index] != b'(' {
            return Some((
                VALUE_ERROR,
                "unsupported format character".to_string(),
            ));
        }
        index += 1;
        let start = index;
        while index < bytes.len() && bytes[index] != b')' {
            index += 1;
        }
        if index >= bytes.len() {
            return Some((VALUE_ERROR, "incomplete format key".to_string()));
        }
        let key = &text[start..index];
        if !KEYS.contains(&key) {
            return Some((exc::KEY_ERROR, format!("'{key}'")));
        }
        index += 1;
        if index >= bytes.len() {
            return Some((VALUE_ERROR, "incomplete format".to_string()));
        }
        let conversion = bytes[index];
        index += 1;
        if matches!(conversion, b's' | b'r' | b'a') {
            continue;
        }
        if conversion.is_ascii_alphabetic() {
            // `%(prog)d` applies a numeric conversion to a str argument.
            return Some((
                TYPE_ERROR,
                "%d format: a real number is required, not str".to_string(),
            ));
        }
        return Some((
            VALUE_ERROR,
            "unsupported format character".to_string(),
        ));
    }
    None
}

fn add_argument(parser: i64, args: &[i64], keywords: &[(String, i64)], group: usize) -> i64 {
    let Some(state) = parser_ref(parser) else {
        return attribute_error("add_argument");
    };
    let prefixes = state.prefix_chars.clone();
    let argument_default = state.argument_default;
    let conflict_handler = state.conflict_handler.clone();
    let parser_defaults = state.defaults.clone();
    let in_mutex_group = state.groups.get(group).is_some_and(|group| group.mutex);

    // Split positional names from optional flags.
    let mut names: Vec<String> = Vec::with_capacity(args.len());
    for &arg in args {
        let Some(name) = value::as_str(arg) else {
            return type_error(&format!(
                "add_argument() argument names must be str, not {}",
                value::type_name(arg)
            ));
        };
        if name.is_empty() {
            return value_error("argument names must not be empty");
        }
        names.push(name.to_string());
    }
    let mut seen_keywords = std::collections::HashSet::new();
    let mut type_fn = NONE;
    let mut default: Option<i64> = None;
    let mut required: Option<bool> = None;
    let mut action_value: Option<ActionKind> = None;
    let mut custom_action_value = NONE;
    let mut action_raw = NONE;
    let mut help_text: Option<String> = None;
    let mut dest: Option<String> = None;
    let mut nargs: Option<Nargs> = None;
    let mut choices: Option<Vec<i64>> = None;
    let mut metavar: Option<String> = None;
    let mut metavar_parts: Option<Vec<String>> = None;
    let mut const_value: Option<i64> = None;
    let mut version: Option<String> = None;
    let mut deprecated = false;
    for (name, argument) in keywords {
        if !seen_keywords.insert(name.as_str()) {
            return type_error(&format!(
                "add_argument() got multiple values for argument '{name}'"
            ));
        }
        match name.as_str() {
            "type" => {
                // A string names a registered type (`parser.register('type',
                // name, callable)`); resolution happens after all keywords are
                // parsed so registration order does not matter.
                if *argument != NONE
                    && value::as_str(*argument).is_none()
                    && value::as_function(*argument).is_none()
                    && value::as_class(*argument).is_none()
                    && value::as_ext_function(*argument).is_none()
                    && !crate::modules::extension::ext_object_is_callable(*argument)
                    && !is_file_type_marker(*argument)
                {
                    return type_error(&format!(
                        "{} is not callable",
                        value::repr(*argument)
                    ));
                }
                let file_type_value = (*argument == file_type_class())
                    || value::as_function(*argument)
                        .is_some_and(|function| function.name == "FileType");
                if file_type_value {
                    return type_error(&format!(
                        "{} is a FileType class object, instance of it must be passed",
                        value::repr(*argument)
                    ));
                }
                type_fn = *argument;
            }
            "default" => default = Some(*argument),
            "required" => required = Some(value::truthy(*argument)),
            "action" => match action_from_value(parser, *argument) {
                Ok((action, custom)) => {
                    action_value = action;
                    custom_action_value = custom;
                    action_raw = *argument;
                }
                Err(err) => return err,
            },
            "help" => match value::as_str(*argument) {
                Some(text) => match check_help(text) {
                    Ok(()) => help_text = Some(text.to_string()),
                    Err(err) => return err,
                },
                None => return type_error("add_argument() help must be str"),
            },
            "dest" => match value::as_str(*argument) {
                Some(text) => dest = Some(text.to_string()),
                None => return type_error("add_argument() dest must be str"),
            },
            "nargs" => match nargs_from_value(*argument) {
                Ok(value) => nargs = Some(value),
                Err(err) => return err,
            },
            "choices" => match choices_from_value(*argument) {
                Ok(value) => choices = value,
                Err(err) => return err,
            },
            "metavar" => {
                if let Some(text) = value::as_str(*argument) {
                    metavar = Some(text.to_string());
                } else if let Some(items) =
                    value::as_list(*argument).or_else(|| value::as_tuple(*argument))
                {
                    let mut parts = Vec::with_capacity(items.len());
                    for item in items {
                        match value::as_str(*item) {
                            Some(part) => parts.push(part.to_string()),
                            None => return type_error("add_argument() metavar must be str"),
                        }
                    }
                    metavar = parts.first().cloned();
                    metavar_parts = Some(parts);
                } else {
                    return type_error("add_argument() metavar must be str");
                }
            }
            "const" => const_value = Some(*argument),
            "deprecated" => deprecated = value::truthy(*argument),
            "version" => match value::as_str(*argument) {
                Some(text) => version = Some(text.to_string()),
                None => return type_error("add_argument() version must be str"),
            },
            _ => {
                return type_error(&format!(
                    "add_argument() got an unexpected keyword argument '{name}'"
                ));
            }
        }
    }

    if names.is_empty() {
        if let Some(explicit) = dest.as_ref() {
            names.push(explicit.clone());
        } else {
            return type_error("add_argument() requires at least one argument name");
        }
    }
    if let Some(name) = value::as_str(type_fn) {
        let name = name.to_string();
        let resolution = parser_ref(parser).and_then(|state| {
            state
                .registered
                .iter()
                .rev()
                .find(|(kind, registered, _)| kind == "type" && *registered == name)
                .map(|(_, _, item)| *item)
        });
        let Some(resolved) = resolution else {
            return type_error(&format!("'{name}' is not callable"));
        };
        type_fn = resolved;
    }
    if let Some(parts) = &metavar_parts {
        let nargs = nargs.unwrap_or(Nargs::Single);
        let ok = match nargs {
            Nargs::Single | Nargs::Optional => parts.len() == 1,
            Nargs::Exact(count) => parts.len() == count,
            Nargs::ZeroOrMore => matches!(parts.len(), 1 | 2),
            Nargs::OneOrMore => parts.len() == 2,
            Nargs::Parser => parts.len() == 1,
            Nargs::Remainder => true,
        };
        if !ok {
            return value_error("length of metavar tuple does not match nargs");
        }
    }
    if action_value == Some(ActionKind::BooleanOptional) && const_value.is_some() {
        return type_error(
            "BooleanOptionalAction.__init__() got an unexpected keyword argument 'const'",
        );
    }

    let positional = !names.iter().any(|name| starts_with_prefix(name, &prefixes));
    if !positional {
        if let Some(name) = names
            .iter()
            .find(|name| !starts_with_prefix(name, &prefixes))
        {
            return value_error(&format!(
                "invalid option string '{name}': must start with a character '{}'",
                prefixes.chars().next().unwrap_or('-')
            ));
        }
    }
    if positional && names.len() > 1 {
        return type_error("add_argument() accepts one positional name");
    }
    if positional {
        if let Some(explicit) = dest.as_ref() {
            if explicit != &names[0] {
                return type_error(
                    "dest supplied twice for positional argument, did you mean metavar?",
                );
            }
        }
    }
    if positional && required == Some(true) {
        return type_error("'required' is an invalid argument for positionals");
    }
    if positional && nargs == Some(Nargs::Exact(0)) {
        return value_error("nargs for positionals must be != 0");
    }

    let action = action_value.unwrap_or(ActionKind::Store);
    let custom = custom_action_value != NONE;
    if !custom {
        // CPython's built-in actions are classes with their own `__init__`
        // signature; a keyword the class does not declare is a TypeError
        // rather than silently accepted.
        for (name, _) in keywords {
            let allowed = match name.as_str() {
                "type" | "choices" | "nargs" => {
                    matches!(action, ActionKind::Store | ActionKind::Append)
                }
                "const" => matches!(
                    action,
                    ActionKind::Store
                        | ActionKind::Append
                        | ActionKind::StoreConst
                        | ActionKind::AppendConst
                ),
                "metavar" => matches!(
                    action,
                    ActionKind::Store
                        | ActionKind::Append
                        | ActionKind::StoreConst
                        | ActionKind::AppendConst
                ),
                "required" => !matches!(action, ActionKind::Help | ActionKind::Version),
                "version" => action == ActionKind::Version,
                "deprecated" => action != ActionKind::Version,
                "default" | "help" | "dest" | "action" => true,
                _ => false,
            };
            if !allowed {
                return type_error(&format!(
                    "{}() got an unexpected keyword argument '{name}'",
                    action_class_display(action)
                ));
            }
        }
        if positional {
            if matches!(action, ActionKind::Help | ActionKind::Version) {
                return type_error(&format!(
                    "{}() got an unexpected keyword argument 'required'",
                    action_class_display(action)
                ));
            }
            if action.takes_no_value() {
                return value_error(&format!(
                    "action {} is not valid for positional arguments",
                    value::repr(action_raw)
                ));
            }
        }
        if matches!(action, ActionKind::Store | ActionKind::Append)
            && nargs == Some(Nargs::Exact(0))
        {
            let name = if action == ActionKind::Append {
                "append"
            } else {
                "store"
            };
            return value_error(&format!(
                "nargs for {name} actions must be != 0; if you have nothing to \
                 store, actions such as store true or store const may be more \
                 appropriate"
            ));
        }
        if matches!(action, ActionKind::Store | ActionKind::Append)
            && const_value.is_some()
            && nargs != Some(Nargs::Optional)
        {
            return value_error("nargs must be '?' to supply const");
        }
    }
    if action == ActionKind::Version && version.is_none() {
        version = Some("%(prog)s".to_string());
    }

    let derived_dest = match dest {
        Some(dest) => dest,
        None if positional => names[0].clone(),
        None => dest_for(&names, &prefixes),
    };
    if derived_dest.is_empty() {
        return type_error("dest= is required for options like '--'");
    }

    if action == ActionKind::BooleanOptional && !positional {
        if let Some(flag) = names.iter().find(|name| name.starts_with("--no-")) {
            return value_error(&format!(
                "invalid option name '{flag}' for BooleanOptionalAction"
            ));
        }
    }
    let mut flags = names;
    let mut negative_flags: Vec<String> = Vec::new();
    if action == ActionKind::BooleanOptional && !positional {
        // CPython lists every negative spelling immediately after its positive
        // one (`--foo, --no-foo`), and only for long options.
        let prefix = flags
            .iter()
            .find(|flag| is_long_flag(flag.as_str(), &prefixes))
            .and_then(|flag| flag.chars().next())
            .unwrap_or('-');
        let mut expanded = Vec::with_capacity(flags.len() * 2);
        for flag in flags.drain(..) {
            let long = is_long_flag(&flag, &prefixes);
            expanded.push(flag.clone());
            if long {
                let body: String = flag.chars().skip_while(|c| *c == prefix).collect();
                let negative = format!("{prefix}{prefix}no-{body}");
                negative_flags.push(negative.clone());
                expanded.push(negative);
            }
        }
        flags = expanded;
    }

    let nargs = nargs.unwrap_or(Nargs::Single);
    // CPython's precedence: an explicit `default=`, then the parser-level
    // `set_defaults`/`parents` entry for this dest, then `argument_default`,
    // then the action's own default.
    let default = match default {
        Some(default) => default,
        None => {
            if let Some((_, default)) = parser_defaults
                .iter()
                .find(|(name, _)| *name == derived_dest)
            {
                *default
            } else if argument_default != NONE {
                argument_default
            } else {
                match action {
                    ActionKind::StoreFalse => value::TRUE,
                    ActionKind::StoreTrue => value::FALSE,
                    ActionKind::Help | ActionKind::Version => text_value(SUPPRESS),
                    _ => NONE,
                }
            }
        }
    };
    let const_value = const_value.unwrap_or(NONE);
    let required = if positional {
        // CPython's `_get_positional_kwargs`: `PARSER` arguments are still
        // required; only these nargs spellings mark a positional optional.
        !matches!(
            nargs,
            Nargs::Optional | Nargs::ZeroOrMore | Nargs::Remainder
        )
    } else {
        required.unwrap_or(false)
    };
    if in_mutex_group && required {
        return value_error("mutually exclusive arguments must be optional");
    }

    let mut spec = ArgSpec {
        flags,
        negative_flags,
        dest: derived_dest,
        positional,
        action,
        type_fn,
        default,
        const_value,
        required,
        help: help_text.unwrap_or_default(),
        nargs,
        choices: choices.clone(),
        metavar,
        metavar_parts,
        group,
        deprecated,
        version: version.unwrap_or_default(),
        action_obj: NONE,
        custom_action: NONE,
    };
    // The action object is created before the conflict check, like CPython: a
    // user constructor that raises (or a registered action class) runs here.
    let action_obj = if custom_action_value != NONE {
        match instantiate_custom_action(custom_action_value, &spec, keywords) {
            Ok(instance) => instance,
            Err(error) => return error,
        }
    } else {
        action_instance(&spec)
    };
    if exc::pending() {
        return NONE;
    }
    spec.action_obj = action_obj;
    spec.custom_action = if custom_action_value != NONE {
        action_obj
    } else {
        NONE
    };
    crate::heap::add_thread_root(action_obj);

    // Duplicate handling and insertion. Errors are raised after the guard is
    // dropped: raising allocates, and the guard holds the collector lock.
    let mut conflict: Option<String> = None;
    let mut replaced = false;
    {
        let Some(mut parser_state) = parser_mut(parser) else {
            return attribute_error("add_argument");
        };
        if let Some(position) = parser_state.options.iter().position(|existing| {
            !spec.positional
                && !existing.positional
                && existing
                    .flags
                    .iter()
                    .chain(existing.negative_flags.iter())
                    .any(|flag| spec.flags.contains(flag) || spec.negative_flags.contains(flag))
        }) {
            if conflict_handler == "resolve" {
                let old_group = parser_state.options[position].group;
                parser_state.options[position] = spec.clone();
                replaced = true;
                if old_group < parser_state.groups.len() {
                    parser_state.groups[old_group]
                        .members
                        .retain(|index| *index != position);
                }
                if group < parser_state.groups.len() {
                    parser_state.groups[group].members.push(position);
                }
            } else {
                let flag = spec
                    .flags
                    .iter()
                    .chain(spec.negative_flags.iter())
                    .find(|flag| {
                        parser_state.options.iter().any(|existing| {
                            existing.flags.contains(*flag)
                                || existing.negative_flags.contains(*flag)
                        })
                    })
                    .map(|flag| (*flag).clone())
                    .unwrap_or_default();
                conflict = Some(flag);
            }
        }
        if conflict.is_none() && !replaced {
            let index = parser_state.options.len();
            if group < parser_state.groups.len() {
                parser_state.groups[group].members.push(index);
            }
            parser_state.options.push(spec.clone());
        }
    }
    if let Some(flag) = conflict {
        return raise_argument_error(
            NONE,
            &format!("conflicting option string: {flag}"),
        );
    }

    if spec.type_fn != NONE {
        crate::heap::write_barrier_edge(parser_state_value(parser).unwrap_or(parser), spec.type_fn);
    }
    if spec.default != NONE {
        crate::heap::write_barrier_edge(parser_state_value(parser).unwrap_or(parser), spec.default);
    }
    if spec.const_value != NONE {
        crate::heap::write_barrier_edge(
            parser_state_value(parser).unwrap_or(parser),
            spec.const_value,
        );
    }
    if let Some(items) = choices {
        for item in items {
            crate::heap::write_barrier_edge(parser_state_value(parser).unwrap_or(parser), item);
        }
    }
    action_obj
}

/// Instantiates a user-defined/registered action class with CPython's
/// `add_argument` keyword set (`option_strings`, `dest`, the caller's own
/// keywords and `required=True` for positionals).
fn instantiate_custom_action(
    class: i64,
    spec: &ArgSpec,
    keywords: &[(String, i64)],
) -> Result<i64, i64> {
    let mut values = Vec::new();
    for (name, item) in keywords {
        if name == "action" || name == "dest" || name == "option_strings" {
            continue;
        }
        values.push((name.clone(), *item));
    }
    let dest = text_value(&spec.dest);
    let mut flags = Vec::with_capacity(spec.flags.len());
    let roots_source: Vec<i64> = values.iter().map(|(_, item)| *item).collect();
    let roots = crate::heap::root_values(&roots_source);
    for flag in &spec.flags {
        flags.push(text_value(flag));
    }
    let option_strings = value::list_new(flags);
    let keep = crate::heap::root_values(&[dest, option_strings]);
    values.push(("dest".to_string(), dest));
    values.push(("option_strings".to_string(), option_strings));
    if spec.positional && spec.required {
        values.push(("required".to_string(), value::TRUE));
    }
    let mut pairs = Vec::with_capacity(values.len() * 2);
    for (name, item) in &values {
        pairs.push(text_value(name));
        pairs.push(*item);
    }
    let pair_roots = crate::heap::root_values(&pairs);
    let instance =
        crate::builtins::call_kw(class, 0, std::ptr::null(), values.len(), pairs.as_ptr());
    crate::heap::release_roots(pair_roots);
    crate::heap::release_roots(keep);
    crate::heap::release_roots(roots);
    if exc::pending() {
        return Err(NONE);
    }
    Ok(instance)
}

/// Builds the `argparse.Action` instance `add_argument` returns.
fn action_instance(spec: &ArgSpec) -> i64 {
    let instance = value::instance_new(action_class());
    let keep = value::list_new(Vec::new());
    let roots = crate::heap::root_values(&[instance, keep]);
    let set = |name: &str, item: i64| {
        value::instance_setattr(instance, name.to_string(), item);
    };
    let mut option_values = Vec::with_capacity(spec.flags.len());
    for flag in &spec.flags {
        let item = text_value(flag);
        root_value(keep, item);
        option_values.push(item);
    }
    set("option_strings", value::list_new(option_values));
    let dest = text_value(&spec.dest);
    root_value(keep, dest);
    set("dest", dest);
    set(
        "nargs",
        match spec.nargs {
            Nargs::Single => NONE,
            Nargs::Optional => text_value("?"),
            Nargs::ZeroOrMore => text_value("*"),
            Nargs::OneOrMore => text_value("+"),
            Nargs::Exact(count) => tagged_int(count as i64),
            Nargs::Remainder => text_value("..."),
            Nargs::Parser => text_value("A..."),
        },
    );
    set("const", spec.const_value);
    set("default", spec.default);
    set("type", spec.type_fn);
    set(
        "choices",
        match &spec.choices {
            Some(items) => value::list_new(items.clone()),
            None => NONE,
        },
    );
    set("required", value::bool_value(spec.required));
    if !spec.help.is_empty() {
        let help = text_value(&spec.help);
        root_value(keep, help);
        set("help", help);
    } else {
        set("help", NONE);
    }
    let metavar = match (&spec.metavar_parts, &spec.metavar) {
        (Some(parts), _) => {
            let mut values = Vec::with_capacity(parts.len());
            for part in parts {
                let item = text_value(part);
                root_value(keep, item);
                values.push(item);
            }
            value::tuple_new(values)
        }
        (None, Some(metavar)) => {
            let item = text_value(metavar);
            root_value(keep, item);
            item
        }
        (None, None) => NONE,
    };
    set("metavar", metavar);
    set("deprecated", value::bool_value(spec.deprecated));
    crate::heap::release_roots(roots);
    instance
}

/// `add_argument_group(title=None, description=None)` and
/// `add_mutually_exclusive_group(required=False)`.
fn add_argument_group(
    parser: i64,
    args: &[i64],
    keywords: &[(String, i64)],
    parent: usize,
    mutex: bool,
    _unused_required: bool,
) -> i64 {
    let mut title = None;
    let mut description = None;
    let mut required = false;
    if mutex {
        // `required` may be positional in CPython (deprecated) or a keyword.
        if let Some(argument) = args.first().copied() {
            required = value::truthy(argument);
        }
    } else {
        if let Some(argument) = args.first().copied() {
            match value::as_str(argument) {
                Some(text) => title = Some(text.to_string()),
                None => return type_error("add_argument_group() title must be str"),
            }
        }
        if let Some(argument) = args.get(1).copied() {
            match value::as_str(argument) {
                Some(text) => description = Some(text.to_string()),
                None => return type_error("add_argument_group() description must be str"),
            }
        }
    }
    for (name, argument) in keywords {
        match name.as_str() {
            "title" if !mutex => match value::as_str(*argument) {
                Some(text) => title = Some(text.to_string()),
                None => return type_error("add_argument_group() title must be str"),
            },
            "description" if !mutex => match value::as_str(*argument) {
                Some(text) => description = Some(text.to_string()),
                None => return type_error("add_argument_group() description must be str"),
            },
            "required" if mutex => required = value::truthy(*argument),
            // `_ArgumentGroup` accepts the container's settings as keyword
            // arguments; `prefix_chars` is documented as deprecated.
            "prefix_chars" if !mutex => {
                if value::as_str(*argument).is_none() {
                    return type_error("add_argument_group() prefix_chars must be str");
                }
                warn_callsite(
                    "The use of the undocumented 'prefix_chars' parameter in \
                     ArgumentParser.add_argument_group() is deprecated.",
                    exc::DEPRECATION_WARNING,
                );
            }
            "conflict_handler" | "argument_default" if !mutex => {}
            _ => {
                return type_error(&format!(
                    "add_argument_group() got an unexpected keyword argument '{name}'"
                ));
            }
        }
    }
    if !mutex {
        required = false;
    }
    let group = GroupState {
        title,
        description,
        mutex,
        parent,
        required,
        members: Vec::new(),
    };
    let index = {
        let Some(mut state) = parser_mut(parser) else {
            return attribute_error("add_argument_group");
        };
        let index = state.groups.len();
        state.groups.push(group);
        index
    };
    handle_namespace(parser, index, if mutex { "mutex" } else { "group" })
}

fn handle_namespace(parser: i64, group: usize, kind: &str) -> i64 {
    let marker = text_value(kind);
    let mut pairs = vec![
        (HANDLE.to_string(), marker),
        (HANDLE_PARSER.to_string(), parser),
        (HANDLE_GROUP.to_string(), tagged_int(group as i64)),
    ];
    if kind == "mutex" {
        let required = parser_ref(parser)
            .and_then(|state| state.groups.get(group))
            .is_some_and(|group| group.required);
        pairs.push(("required".to_string(), value::bool_value(required)));
    } else if kind == "subparsers" {
        let required = parser_ref(parser)
            .and_then(|state| state.subparsers.as_ref())
            .is_some_and(|subparsers| subparsers.required);
        pairs.push(("required".to_string(), value::bool_value(required)));
    }
    let handle = value::namespace_new(pairs);
    // Group objects are raw namespace payloads, not `argparse.Namespace`
    // class instances, so expose the handle methods directly as bound native
    // functions. Reading them as attributes (`group.add_argument`) must work
    // even before the call, so each spelling is a namespace pair.
    let methods: Vec<(&str, usize)> = match kind {
        "subparsers" => vec![(
            "add_parser",
            namespace_add_parser_entry as *const () as usize,
        )],
        "mutex" => vec![
            (
                "add_argument",
                namespace_add_argument_entry as *const () as usize,
            ),
            (
                "add_mutually_exclusive_group",
                namespace_add_mutually_exclusive_group_entry as *const () as usize,
            ),
        ],
        _ => vec![
            (
                "add_argument",
                namespace_add_argument_entry as *const () as usize,
            ),
            (
                "add_argument_group",
                namespace_add_argument_group_entry as *const () as usize,
            ),
            (
                "add_mutually_exclusive_group",
                namespace_add_mutually_exclusive_group_entry as *const () as usize,
            ),
        ],
    };
    let mut bound_methods = Vec::with_capacity(methods.len());
    for (display, entry) in methods {
        let function_name = match display {
            "add_argument" => "handle.add_argument",
            "add_argument_group" => "handle.add_argument_group",
            "add_mutually_exclusive_group" => "handle.add_mutually_exclusive_group",
            "add_parser" => "handle.add_parser",
            _ => "handle.method",
        };
        let function = value::native_function_new("argparse", function_name, usize::MAX);
        value::function_set_signature(function, method_signature());
        value::function_set_full_entry(function, entry);
        let bound = value::partial_new(function, vec![handle]);
        bound_methods.push((display.to_string(), bound, function));
    }
    let roots = crate::heap::root_values(
        &bound_methods
            .iter()
            .flat_map(|(_, bound, function)| [*bound, *function])
            .collect::<Vec<_>>(),
    );
    if let Some(mut pairs) = value::namespace_pairs_mut(handle) {
        for (display, bound, _) in &bound_methods {
            pairs.pairs.push((display.clone(), *bound));
        }
    }
    crate::heap::release_roots(roots);
    handle
}

/// `add_subparsers(dest=None, required=False, title=None, description=None,
/// metavar=None, help=None, prog=None)`.
fn add_subparsers(parser: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut dest = None;
    let mut required = false;
    let mut title = None;
    let mut description = None;
    let mut metavar = None;
    let mut help = String::new();
    let mut prog = None;
    let mut positional_index = 0usize;
    for (name, argument) in keywords {
        match name.as_str() {
            "dest" => match value::as_str(*argument) {
                Some(text) => dest = Some(text.to_string()),
                None => return type_error("add_subparsers() dest must be str"),
            },
            "required" => required = value::truthy(*argument),
            "title" => match value::as_str(*argument) {
                Some(text) => title = Some(text.to_string()),
                None => return type_error("add_subparsers() title must be str"),
            },
            "description" => match value::as_str(*argument) {
                Some(text) => description = Some(text.to_string()),
                None => return type_error("add_subparsers() description must be str"),
            },
            "metavar" => match value::as_str(*argument) {
                Some(text) => metavar = Some(text.to_string()),
                None => return type_error("add_subparsers() metavar must be str"),
            },
            "help" => match value::as_str(*argument) {
                Some(text) => match check_help(text) {
                    Ok(()) => help = text.to_string(),
                    Err(err) => return err,
                },
                None => return type_error("add_subparsers() help must be str"),
            },
            "prog" => match value::as_str(*argument) {
                Some(text) => prog = Some(text.to_string()),
                None => return type_error("add_subparsers() prog must be str"),
            },
            // CPython passes `parser_class` through to `_SubParsersAction`.
            "parser_class" => {}
            _ => {
                return type_error(&format!(
                    "add_subparsers() got an unexpected keyword argument '{name}'"
                ));
            }
        }
    }
    while let Some(argument) = args.get(positional_index).copied() {
        positional_index += 1;
        match positional_index {
            1 => match value::as_str(argument) {
                Some(text) => dest = Some(text.to_string()),
                None => return type_error("add_subparsers() dest must be str"),
            },
            _ => return type_error("add_subparsers() takes at most one positional argument"),
        }
    }
    let Some(view) = view(parser) else {
        return attribute_error("add_subparsers");
    };
    if view.subparsers.is_some() {
        return value_error("cannot have multiple subparser arguments");
    }
    if prog.is_none() {
        prog = Some(positionals_usage_line(&view, default_formatter_width()));
    }
    // `title`/`description` create the subparsers action's own display group;
    // a description without a title defaults the title to "subcommands".
    if title.is_none() && description.is_some() {
        title = Some("subcommands".to_string());
    }
    let Some(mut state) = parser_mut(parser) else {
        return attribute_error("add_subparsers");
    };
    state.subparsers = Some(SubparsersState {
        dest,
        required,
        title,
        description,
        metavar,
        help,
        prog,
        parsers: Vec::new(),
    });
    drop(state);
    handle_namespace(parser, 0, "subparsers")
}

/// `subparsers.add_parser(name, **kwargs)`.
fn add_parser(parser: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let Some(name_value) = args.first().copied() else {
        return type_error("add_parser() requires a name");
    };
    let Some(name) = value::as_str(name_value).map(str::to_string) else {
        return type_error("add_parser() name must be str");
    };
    let mut slots = vec![NONE; 15];
    let mut help_text = String::new();
    let mut aliases: Vec<String> = Vec::new();
    let mut explicit_prog = false;
    let mut deprecated = false;
    for (keyword, argument) in keywords {
        match keyword.as_str() {
            "prog" => {
                slots[0] = *argument;
                explicit_prog = true;
            }
            "usage" => slots[1] = *argument,
            "description" => slots[2] = *argument,
            "epilog" => slots[3] = *argument,
            "parents" => slots[4] = *argument,
            "formatter_class" => slots[5] = *argument,
            "prefix_chars" => slots[6] = *argument,
            "fromfile_prefix_chars" => slots[7] = *argument,
            "argument_default" => slots[8] = *argument,
            "conflict_handler" => slots[9] = *argument,
            "add_help" => slots[10] = *argument,
            "allow_abbrev" => slots[11] = *argument,
            "exit_on_error" => slots[12] = *argument,
            "suggest_on_error" => slots[13] = *argument,
            "color" => slots[14] = *argument,
            "help" => match value::as_str(*argument) {
                Some(text) => match check_help(text) {
                    Ok(()) => help_text = text.to_string(),
                    Err(err) => return err,
                },
                None => return type_error("add_parser() help must be str"),
            },
            "aliases" => {
                let Some(items) = value::as_list(*argument).or_else(|| value::as_tuple(*argument))
                else {
                    return type_error("add_parser() aliases must be a list or tuple");
                };
                for item in items {
                    match value::as_str(*item) {
                        Some(alias) => aliases.push(alias.to_string()),
                        None => return type_error("add_parser() aliases must be strings"),
                    }
                }
            }
            "deprecated" => deprecated = value::truthy(*argument),
            _ => {
                return type_error(&format!(
                    "add_parser() got an unexpected keyword argument '{keyword}'"
                ));
            }
        }
    }
    let Some(parent) = parser_ref(parser) else {
        return attribute_error("add_parser");
    };
    let parent_test_mode = parent.test_mode;
    let subparsers_prog = parent
        .subparsers
        .as_ref()
        .and_then(|subparsers| subparsers.prog.clone());
    // `prog` is `"<subparsers prog> <name>"`; CPython errors when no
    // positional command name could be derived.
    let base_prog = match subparsers_prog {
        Some(prog) => prog,
        None => {
            return value_error("missing prog prefix for the subparsers action");
        }
    };
    let roots = value::list_new(Vec::new());
    if !explicit_prog {
        let prog = text_value(&format!("{base_prog} {name}"));
        root_value(roots, prog);
        slots[0] = prog;
    }
    let child = new_parser(&slots);
    if exc::pending() {
        return NONE;
    }
    if parent_test_mode {
        set_test_mode(child);
    }
    let mut error: Option<String> = None;
    {
        let Some(mut state) = parser_mut(parser) else {
            return attribute_error("add_parser");
        };
        match state.subparsers.as_mut() {
            Some(subparsers) => {
                if subparsers.find(&name).is_some() {
                    error = Some(format!("conflicting subparser: {name}"));
                } else if let Some(alias) = aliases
                    .iter()
                    .find(|alias| subparsers.find(alias).is_some())
                {
                    error = Some(format!("conflicting subparser alias: {alias}"));
                } else {
                    subparsers.parsers.push(SubparserEntry {
                        name: name.clone(),
                        aliases: aliases.clone(),
                        parser: child,
                        help: help_text.clone(),
                        deprecated,
                    });
                }
            }
            None => error = Some("cannot have multiple subparser arguments".to_string()),
        }
    }
    if let Some(message) = error {
        return value_error(&message);
    }
    crate::heap::write_barrier_edge(parser_state_value(parser).unwrap_or(parser), child);
    child
}

fn upsert(pairs: &mut Vec<(String, i64)>, name: &str, item: i64) {
    if let Some(entry) = pairs.iter_mut().find(|(key, _)| key == name) {
        entry.1 = item;
    } else {
        pairs.push((name.to_string(), item));
    }
}

/// `set_defaults(**kwargs)`.
/// `ArgumentParser.register(registry_name, value, object)`.
fn register_method(parser: i64, args: &[i64]) -> i64 {
    if args.len() != 3 {
        return type_error(&format!(
            "register() takes 3 arguments ({} given)",
            args.len()
        ));
    }
    let (Some(kind), Some(name)) = (value::as_str(args[0]), value::as_str(args[1])) else {
        return type_error("register() registry name and value must be str");
    };
    let Some(mut state) = parser_mut(parser) else {
        return attribute_error("register");
    };
    state
        .registered
        .retain(|(existing_kind, existing_name, _)| existing_kind != kind || existing_name != name);
    state
        .registered
        .push((kind.to_string(), name.to_string(), args[2]));
    NONE
}

fn set_defaults(parser: i64, keywords: &[(String, i64)]) -> i64 {
    let mut updates = Vec::with_capacity(keywords.len());
    for (name, item) in keywords {
        updates.push((name.clone(), *item));
    }
    if let Some(mut state) = parser_mut(parser) {
        for (name, item) in &updates {
            upsert(&mut state.defaults, name, *item);
            // CPython also replaces the default on every matching action.
            for spec in state.options.iter_mut() {
                if spec.dest == *name {
                    spec.default = *item;
                }
            }
        }
    }
    for (_, item) in updates {
        if item != NONE {
            crate::heap::write_barrier_edge(parser_state_value(parser).unwrap_or(parser), item);
        }
    }
    NONE
}

/// `get_default(dest)`.
fn get_default(parser: i64, args: &[i64]) -> i64 {
    let Some(argument) = args.first().copied() else {
        return type_error("get_default() requires a dest");
    };
    let Some(dest) = value::as_str(argument) else {
        return type_error("get_default() dest must be str");
    };
    let Some(state) = parser_ref(parser) else {
        return attribute_error("get_default");
    };
    // CPython scans the actions first, returning the first non-None default,
    // then falls back to the parser-level defaults.
    if let Some(spec) = state
        .options
        .iter()
        .find(|spec| spec.dest == dest && spec.default != NONE)
    {
        return spec.default;
    }
    state
        .defaults
        .iter()
        .find(|(name, _)| name.as_str() == dest)
        .map(|(_, item)| *item)
        .unwrap_or(NONE)
}

// -------------------------------------------------------------------------
// Parsing
// -------------------------------------------------------------------------

/// Snapshot of the parser definition used by the scanner and formatter.
#[derive(Clone)]
struct View {
    prog: String,
    usage: Option<String>,
    description: Option<String>,
    epilog: Option<String>,
    formatter_class: i64,
    prefix_chars: String,
    fromfile_prefix_chars: Option<String>,
    allow_abbrev: bool,
    exit_on_error: bool,
    suggest_on_error: bool,
    color: bool,
    options: Vec<ArgSpec>,
    groups: Vec<GroupState>,
    subparsers: Option<SubparsersState>,
    defaults: Vec<(String, i64)>,
    test_mode: bool,
}

impl View {
    /// Whether the active formatter derives from `name`.
    fn formatter_is(&self, name: &str) -> bool {
        value::is_subclass_of(self.formatter_class, cached_module_class(name))
    }

    fn allocator_formatter(&self) -> bool {
        self.formatter_is("ArgumentDefaultsHelpFormatter")
    }

    fn metavar_formatter(&self) -> bool {
        self.formatter_is("MetavarTypeHelpFormatter")
    }

    fn raw_description(&self) -> bool {
        self.formatter_is("RawTextHelpFormatter")
            || self.formatter_is("RawDescriptionHelpFormatter")
    }

    fn raw_text(&self) -> bool {
        self.formatter_is("RawTextHelpFormatter")
    }

    /// The display group holding `spec`'s help entry.
    fn display_group(&self, spec: &ArgSpec) -> usize {
        let group = self.groups.get(spec.group);
        match group {
            Some(group) if group.mutex => group.parent,
            _ => spec.group.min(self.groups.len().saturating_sub(1)),
        }
    }
}

fn view(parser: i64) -> Option<View> {
    let state = parser_ref(parser)?;
    let color = value::instance_attr(parser, "color")
        .map(value::truthy)
        .unwrap_or(state.color);
    Some(View {
        prog: state.prog.clone().unwrap_or_else(default_prog),
        usage: state.usage.clone(),
        description: state.description.clone(),
        epilog: state.epilog.clone(),
        formatter_class: state.formatter_class,
        prefix_chars: state.prefix_chars.clone(),
        fromfile_prefix_chars: state.fromfile_prefix_chars.clone(),
        allow_abbrev: state.allow_abbrev,
        exit_on_error: state.exit_on_error,
        suggest_on_error: state.suggest_on_error,
        color,
        options: state.options.clone(),
        groups: state.groups.clone(),
        subparsers: state.subparsers.clone(),
        defaults: state.defaults.clone(),
        test_mode: state.test_mode,
    })
}

/// CPython 3.14's default `_colorize.Argparse` ANSI palette.
///
/// Every field holds an ANSI SGR prefix. A palette with empty strings is the
/// plain-text formatter, so every rendering path can use `paint`
/// unconditionally and produce byte-identical plain output.
#[derive(Clone)]
struct Palette {
    usage: String,
    prog: String,
    prog_extra: String,
    heading: String,
    summary_long_option: String,
    summary_short_option: String,
    summary_label: String,
    summary_action: String,
    long_option: String,
    short_option: String,
    label: String,
    action: String,
    reset: String,
}

/// `_colorize.ANSIColors` spellings used by the default argparse theme.
const ANSI_BOLD_BLUE: &str = "\x1b[1;34m";
const ANSI_BOLD_MAGENTA: &str = "\x1b[1;35m";
const ANSI_BOLD_CYAN: &str = "\x1b[1;36m";
const ANSI_BOLD_GREEN: &str = "\x1b[1;32m";
const ANSI_BOLD_YELLOW: &str = "\x1b[1;33m";
const ANSI_CYAN: &str = "\x1b[36m";
const ANSI_GREEN: &str = "\x1b[32m";
const ANSI_MAGENTA: &str = "\x1b[35m";
const ANSI_YELLOW: &str = "\x1b[33m";
const ANSI_RESET: &str = "\x1b[0m";

impl Palette {
    fn plain() -> Palette {
        Palette {
            usage: String::new(),
            prog: String::new(),
            prog_extra: String::new(),
            heading: String::new(),
            summary_long_option: String::new(),
            summary_short_option: String::new(),
            summary_label: String::new(),
            summary_action: String::new(),
            long_option: String::new(),
            short_option: String::new(),
            label: String::new(),
            action: String::new(),
            reset: String::new(),
        }
    }

    fn colored() -> Palette {
        Palette {
            usage: ANSI_BOLD_BLUE.to_string(),
            prog: ANSI_BOLD_MAGENTA.to_string(),
            prog_extra: ANSI_MAGENTA.to_string(),
            heading: ANSI_BOLD_BLUE.to_string(),
            summary_long_option: ANSI_CYAN.to_string(),
            summary_short_option: ANSI_GREEN.to_string(),
            summary_label: ANSI_YELLOW.to_string(),
            summary_action: ANSI_GREEN.to_string(),
            long_option: ANSI_BOLD_CYAN.to_string(),
            short_option: ANSI_BOLD_GREEN.to_string(),
            label: ANSI_BOLD_YELLOW.to_string(),
            action: ANSI_BOLD_GREEN.to_string(),
            reset: ANSI_RESET.to_string(),
        }
    }

    fn paint(&self, color: &str, text: &str) -> String {
        if color.is_empty() {
            text.to_string()
        } else {
            format!("{color}{text}{}", self.reset)
        }
    }
}

/// Imports `_colorize`, the stdlib module owning CPython's color policy.
fn colorize_module() -> Option<i64> {
    let name = text_value("_colorize");
    let module = crate::modules::importlib::call("import_module", std::slice::from_ref(&name));
    if exc::pending() {
        exc::clear();
        return None;
    }
    (module != NONE).then_some(module)
}

/// Reads an attribute without letting a missing member leak an exception.
fn colorize_attr(object: i64, name: &str) -> Option<i64> {
    let item = try_action_attr(object, name)?;
    (item != NONE).then_some(item)
}

/// Calls `_colorize.can_colorize()`; `None` when the hook is unavailable.
fn colorize_can_colorize(module: i64) -> Option<bool> {
    let function = colorize_attr(module, "can_colorize")?;
    let roots = crate::heap::root_values(&[function]);
    let result = crate::core::builtins::call(function, 0, std::ptr::null());
    let enabled = if exc::pending() {
        exc::clear();
        None
    } else {
        Some(value::truthy(result))
    };
    crate::heap::release_roots(roots);
    enabled
}

/// Reads the active `_colorize.Theme.argparse` section.
fn palette_from_colorize(module: i64) -> Option<Palette> {
    let theme = colorize_attr(module, "_theme")?;
    let roots = crate::heap::root_values(&[theme]);
    let section = colorize_attr(theme, "argparse");
    let palette = section.and_then(|section| {
        let roots = crate::heap::root_values(&[section]);
        let palette = palette_from_section(section);
        crate::heap::release_roots(roots);
        palette
    });
    crate::heap::release_roots(roots);
    palette
}

/// Reads every `Argparse` theme field, falling back to the defaults when the
/// section is not the expected mapping/dataclass shape.
fn palette_from_section(section: i64) -> Option<Palette> {
    fn field(section: i64, name: &str) -> Option<String> {
        colorize_attr(section, name)
            .and_then(value::as_str)
            .map(str::to_string)
    }
    Some(Palette {
        usage: field(section, "usage")?,
        prog: field(section, "prog")?,
        prog_extra: field(section, "prog_extra")?,
        heading: field(section, "heading")?,
        summary_long_option: field(section, "summary_long_option")?,
        summary_short_option: field(section, "summary_short_option")?,
        summary_label: field(section, "summary_label")?,
        summary_action: field(section, "summary_action")?,
        long_option: field(section, "long_option")?,
        short_option: field(section, "short_option")?,
        label: field(section, "label")?,
        action: field(section, "action")?,
        reset: field(section, "reset")?,
    })
}

/// CPython's `HelpFormatter._set_color`: `color=` plus the stdlib policy.
///
/// `can_colorize()` accounts for `PYTHON_COLORS`, `NO_COLOR`, `FORCE_COLOR`,
/// `TERM=dumb` and `isatty`; consulting the Python hook (rather than reading
/// those variables here) also honours `test.support.force_color` and other
/// callers that monkeypatch the policy.
fn active_palette(color: bool) -> Palette {
    if !color {
        return Palette::plain();
    }
    let Some(module) = colorize_module() else {
        return Palette::plain();
    };
    let roots = crate::heap::root_values(&[module]);
    let palette = if colorize_can_colorize(module) == Some(true) {
        palette_from_colorize(module).unwrap_or_else(Palette::colored)
    } else {
        Palette::plain()
    };
    crate::heap::release_roots(roots);
    palette
}

/// Returns the current Python `sys.<name>` stream, or `NONE`.
fn python_stream(name: &str) -> i64 {
    let sys = crate::modules::module_value_by_name("sys");
    if sys == NONE {
        return NONE;
    }
    crate::methods::getattr(sys, name.as_ptr(), name.len())
}

/// Writes text through `sys.<name>` so `contextlib.redirect_*` and the
/// unittest `StdIOBuffer` see argparse output instead of the process stream.
fn write_stream(name: &str, text: &str) {
    let sys = crate::modules::module_value_by_name("sys");
    if sys != NONE {
        let write = |stream: i64| -> bool {
            if stream == NONE {
                return false;
            }
            let value = text_value(text);
            let roots = crate::heap::root_values(std::slice::from_ref(&value));
            crate::methods::call(stream, b"write".as_ptr(), 5, 1, &value as *const i64);
            crate::heap::release_roots(roots);
            if exc::pending() {
                exc::clear();
                return false;
            }
            true
        };
        let stream = python_stream(name);
        if write(stream) {
            return;
        }
        // CPython's `_print_message` falls back to `sys.stderr` when the
        // selected file is `None` (or not writable); a redirected `None`
        // stdout must not leak to the process stream.
        if name == "stdout" && write(python_stream("stderr")) {
            return;
        }
        return;
    }
    if name == "stderr" {
        let mut stderr = std::io::stderr();
        let _ = stderr.write_all(text.as_bytes());
        let _ = stderr.flush();
    } else {
        let mut stdout = std::io::stdout();
        let _ = stdout.write_all(text.as_bytes());
        let _ = stdout.flush();
    }
}

/// Reports a parse error through the parser's own `error` method, exactly like
/// CPython's `parse_known_args` (`raise ArgumentError` → `self.error(str)`).
/// A subclass override therefore observes the failure (the test suite's
/// `ErrorRaisingArgumentParser` relies on it).
fn fail(parser: i64, view: &View, tag: u32, message: &str) -> i64 {
    if view.test_mode {
        return exc::raise_with_message(tag, message);
    }
    if !view.exit_on_error {
        return raise_argument_error(NONE, message);
    }
    let text = text_value(message);
    let roots = crate::heap::root_values(std::slice::from_ref(&text));
    crate::methods::call(parser, b"error".as_ptr(), 5, 1, &text as *const i64);
    crate::heap::release_roots(roots);
    NONE
}

/// Raises `argparse.ArgumentError(argument, message)`; used for
/// `exit_on_error=False` and for conflicts detected while defining arguments.
fn raise_argument_error(argument: i64, message: &str) -> i64 {
    let class = argument_error_class();
    let text = text_value(message);
    let roots = crate::heap::root_values(&[class, text, argument]);
    let argv = [argument, text];
    let instance = crate::builtins::call(class, argv.len(), argv.as_ptr());
    crate::heap::release_roots(roots);
    if exc::pending() {
        return NONE;
    }
    exc::raise_value(instance)
}

fn print_usage_to_stderr(view: &View) {
    write_stream("stderr", &format_usage_text(view));
}

fn print_help_method(parser: i64, args: &[i64]) -> i64 {
    let file = args.first().copied().unwrap_or(NONE);
    let text = format_help(parser);
    write_text(file, &text)
}

/// Prints the help text to stdout (used by the automatic help action).
fn print_help(parser: i64) {
    write_stream("stdout", &format_help(parser));
}

fn print_usage_method(parser: i64, args: &[i64]) -> i64 {
    let file = args.first().copied().unwrap_or(NONE);
    let text = format_usage(parser);
    write_text(file, &text)
}

fn write_text(file: i64, text: &str) -> i64 {
    if file != NONE {
        let value = text_value(text);
        return crate::methods::call(file, b"write".as_ptr(), "write".len(), 1, [value].as_ptr());
    }
    write_stream("stdout", text);
    NONE
}

fn format_usage(parser: i64) -> String {
    match view(parser) {
        Some(view) => format_usage_text(&view),
        None => {
            attribute_error("format_usage");
            String::new()
        }
    }
}

fn format_help(parser: i64) -> String {
    match view(parser) {
        Some(view) => format_help_text(&view),
        None => {
            attribute_error("format_help");
            String::new()
        }
    }
}

fn error_method(parser: i64, args: &[i64]) -> i64 {
    let Some(argument) = args.first().copied() else {
        return type_error("error() requires a message");
    };
    let Some(view) = view(parser) else {
        return attribute_error("error");
    };
    let message = match value::as_str(argument) {
        Some(text) => text.to_string(),
        None => value::to_string(argument),
    };
    print_usage_to_stderr(&view);
    write_stream("stderr", &format!("{}: error: {}\n", view.prog, message));
    exc::raise_exit(tagged_int(2))
}

fn exit_method(_parser: i64, args: &[i64], keywords: &[(String, i64)]) -> i64 {
    let mut status = args.first().copied().unwrap_or(NONE);
    let mut message = args.get(1).copied().unwrap_or(NONE);
    for (name, argument) in keywords {
        match name.as_str() {
            "status" => status = *argument,
            "message" => message = *argument,
            _ => {
                return type_error(&format!(
                    "ArgumentParser.exit() got an unexpected keyword argument '{name}'"
                ));
            }
        }
    }
    if message != NONE {
        let text = match value::as_str(message) {
            Some(text) => text.to_string(),
            None => value::to_string(message),
        };
        if value::truthy(status) && status != NONE {
            write_stream("stderr", &text);
        } else {
            write_stream("stdout", &text);
        }
    }
    if status == NONE {
        status = tagged_int(0);
    }
    // CPython's `exit` calls `_sys.exit`, which `unittest.mock` patches in the
    // test suite. Route through the module attribute so the patch takes effect
    // (a patched exit returns normally instead of raising `SystemExit`).
    let sys = crate::modules::module_value_by_name("sys");
    let exit = crate::core::methods::getattr(sys, b"exit".as_ptr(), 4);
    if exc::pending() {
        exc::clear();
        return exc::raise_exit(status);
    }
    let _ = crate::core::builtins::call(exit, 1, [status].as_ptr());
    if exc::pending() {
        return NONE;
    }
    NONE
}

/// `parse_args`/`parse_known_args`: binds `args` and `namespace`.
fn parse(
    parser: i64,
    args: &[i64],
    keywords: &[(String, i64)],
    known: bool,
    intermixed: bool,
) -> i64 {
    let Some(view) = view(parser) else {
        return attribute_error(if known {
            "parse_known_args"
        } else {
            "parse_args"
        });
    };
    let method = if known {
        "parse_known_args"
    } else {
        "parse_args"
    };
    if args.len() > 2 {
        return type_error(&format!(
            "ArgumentParser.{method}() takes at most 2 arguments ({} given)",
            args.len()
        ));
    }
    let mut argv_value = args.first().copied().unwrap_or(NONE);
    let mut namespace_value = args.get(1).copied().unwrap_or(NONE);
    let mut saw_args = !args.is_empty();
    let mut saw_namespace = args.len() > 1;
    for (name, argument) in keywords {
        match name.as_str() {
            "args" => {
                if saw_args {
                    return type_error(&format!(
                        "ArgumentParser.{method}() got multiple values for argument 'args'"
                    ));
                }
                argv_value = *argument;
                saw_args = true;
            }
            "namespace" => {
                if saw_namespace {
                    return type_error(&format!(
                        "ArgumentParser.{method}() got multiple values for argument 'namespace'"
                    ));
                }
                namespace_value = *argument;
                saw_namespace = true;
            }
            _ => {
                return type_error(&format!(
                    "ArgumentParser.{method}() got an unexpected keyword argument '{name}'"
                ));
            }
        }
    }

    // Parsed values and default-argv tokens stay reachable from this list so a
    // collection triggered by a later allocation cannot free them.
    let roots = value::list_new(Vec::new());
    let tokens = match argument_tokens(argv_value, roots) {
        Ok(tokens) => tokens,
        Err(err) => return err,
    };

    if intermixed {
        // CPython's `parse_known_intermixed_args` refuses positional actions
        // whose multi-token matching cannot be intermixed.
        let unsupported = view
            .options
            .iter()
            .find(|spec| {
                spec.positional && matches!(spec.nargs, Nargs::Remainder | Nargs::Parser)
            })
            .map(|spec| match spec.nargs {
                Nargs::Remainder => "...",
                _ => "A...",
            })
            .or_else(|| view.subparsers.is_some().then_some("A..."));
        if let Some(nargs) = unsupported {
            return type_error(&format!(
                "parse_intermixed_args: positional arg with nargs={nargs}"
            ));
        }
    }

    let existing = namespace_attr_names(namespace_value);
    let (pairs, extras) = match parse_tokens(parser, &view, &tokens, roots, &existing, intermixed) {
        Ok(result) => result,
        Err(err) => return err,
    };
    let extras_list = value::list_new(extras.clone());
    root_value(roots, extras_list);

    if !known && !extras.is_empty() {
        let rendered: Vec<String> = extras.iter().map(|item| value::to_string(*item)).collect();
        return fail(
            parser,
            &view,
            RUNTIME_ERROR,
            &format!("unrecognized arguments: {}", rendered.join(" ")),
        );
    }

    let namespace = merge_namespace(namespace_value, &pairs);
    if exc::pending() {
        return NONE;
    }
    if known {
        value::tuple_new(vec![namespace, extras_list])
    } else {
        namespace
    }
}

fn argument_tokens(argv: i64, roots: i64) -> Result<Vec<i64>, i64> {
    if argv == NONE {
        let mut tokens = Vec::new();
        for argument in crate::argv().into_iter().skip(1) {
            let token = value::str_alloc(argument);
            root_value(roots, token);
            tokens.push(token);
        }
        return Ok(tokens);
    }
    let items = if let Some(items) = value::as_list(argv) {
        items.to_vec()
    } else if let Some(items) = value::as_tuple(argv) {
        items.to_vec()
    } else {
        return Err(type_error(&format!(
            "parse_args() argument must be a list or tuple, not {}",
            value::type_name(argv)
        )));
    };
    for &token in &items {
        if value::as_str(token).is_none() {
            return Err(type_error(&format!(
                "parse_args() arguments must be str, not {}",
                value::type_name(token)
            )));
        }
    }
    Ok(items)
}

/// Names already present on a caller-supplied namespace, used to decide which
/// defaults CPython would skip (`not hasattr(namespace, dest)`).
fn namespace_attr_names(namespace: i64) -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    if namespace == NONE {
        return names;
    }
    if let Some(pairs) = value::as_namespace(namespace) {
        for (name, _) in pairs {
            names.insert(name.clone());
        }
        return names;
    }
    if let Some(attrs) = value::instance_attributes(namespace) {
        for (name, _) in attrs.snapshot() {
            names.insert(name);
        }
    }
    names
}

fn merge_namespace(namespace: i64, pairs: &[(String, i64)]) -> i64 {
    if namespace == NONE {
        return namespace_instance(pairs);
    }
    // CPython writes every parsed value with `setattr`, so any object with a
    // writable attribute namespace is accepted (`parse_args(namespace=NS())`).
    if let Some(mut state) = value::namespace_pairs_mut(namespace) {
        for (name, item) in pairs {
            upsert(&mut state.pairs, name, *item);
        }
        return namespace;
    }
    if value::as_instance(namespace).is_some() {
        let roots = crate::heap::root_values(std::slice::from_ref(&namespace));
        for (name, item) in pairs {
            value::instance_setattr(namespace, name.clone(), *item);
        }
        crate::heap::release_roots(roots);
        return namespace;
    }
    // CPython writes parsed values with `setattr`, so classes (as in
    // `parse_known_args(args, namespace=C)`) are accepted too.
    if value::as_class(namespace).is_some() {
        let roots = crate::heap::root_values(std::slice::from_ref(&namespace));
        for (name, item) in pairs {
            crate::core::methods::setattr(namespace, name.as_ptr(), name.len(), *item);
        }
        crate::heap::release_roots(roots);
        return namespace;
    }
    type_error(&format!(
        "namespace must be a Namespace, not {}",
        value::type_name(namespace)
    ))
}

struct Scan<'a> {
    view: &'a View,
    parser: i64,
    roots: i64,
    values: Vec<Option<i64>>,
    seen: Vec<bool>,
    group_hit: Vec<Option<usize>>,
    extras: Vec<i64>,
    help_requested: bool,
    subcommand: Option<String>,
    child_pairs: Vec<(String, i64)>,
    /// Index of the first `--` token, which terminates option parsing but is
    /// still part of positional matching (and is stripped from non-REMAINDER
    /// positional values, like CPython's argument pattern).
    terminator: Option<usize>,
    /// Option spellings/dests already warned about as deprecated.
    warned: Vec<String>,
    /// Attributes written by a custom action's namespace during parsing.
    custom_pairs: Vec<(String, i64)>,
    /// Action/parser defaults in CPython's pre-parse namespace order. Custom
    /// actions receive a namespace already carrying these values.
    seed_pairs: Vec<(String, i64)>,
}

impl<'a> Scan<'a> {
    fn fail(&self, tag: u32, message: &str) -> i64 {
        fail(self.parser, self.view, tag, message)
    }

    fn root(&self, value: i64) {
        if value != NONE {
            root_value(self.roots, value);
        }
    }

    /// The namespace CPython hands a custom action: every action/parser
    /// default plus the values parsed so far.
    fn custom_namespace(&self) -> i64 {
        let mut pairs = self.seed_pairs.clone();
        for (index, spec) in self.view.options.iter().enumerate() {
            if let Some(value) = self.values[index] {
                upsert(&mut pairs, &spec.dest, value);
            }
        }
        for (name, value) in &self.custom_pairs {
            upsert(&mut pairs, name, *value);
        }
        if let Some(subparsers) = &self.view.subparsers {
            if let Some(dest) = &subparsers.dest {
                if let Some(command) = &self.subcommand {
                    upsert(&mut pairs, dest, text_value(command));
                }
            }
        }
        namespace_instance(&pairs)
    }

    /// Runs a user-defined/registered action and records the attributes it
    /// wrote into the namespace.
    fn invoke_custom(
        &mut self,
        spec: &ArgSpec,
        values: i64,
        option_string: i64,
    ) -> Result<(), i64> {
        if spec.custom_action == NONE {
            return Ok(());
        }
        let namespace = self.custom_namespace();
        let initial = namespace_attributes(namespace);
        let roots = crate::heap::root_values(&[namespace, values, option_string]);
        let argv = [self.parser, namespace, values, option_string];
        crate::methods::call(
            spec.custom_action,
            b"__call__".as_ptr(),
            8,
            argv.len(),
            argv.as_ptr(),
        );
        crate::heap::release_roots(roots);
        if exc::pending() {
            return Err(NONE);
        }
        for (name, item) in namespace_attributes(namespace) {
            if name.starts_with('\u{0}') {
                continue;
            }
            let unchanged = initial
                .iter()
                .any(|(old_name, old)| *old_name == name && container::equals(*old, item));
            if !unchanged {
                self.root(item);
                upsert(&mut self.custom_pairs, &name, item);
            }
        }
        Ok(())
    }

    /// CPython's `ArgumentParser._warning`: write `prog: warning: ...` to
    /// `sys.stderr`, once per option spelling/destination.
    fn warn_deprecated(&mut self, key: &str, message: String) {
        if self.warned.iter().any(|seen| seen == key) {
            return;
        }
        self.warned.push(key.to_string());
        write_stream(
            "stderr",
            &format!("{}: warning: {}\n", self.view.prog, message),
        );
    }

    /// Converts one raw argument according to the action's live `type`.
    fn convert(&self, spec: &ArgSpec, raw: i64) -> Result<i64, i64> {
        // CPython reads `action.type` at conversion time, so mutating the
        // action object returned by `add_argument` changes the parser.
        let type_fn = if spec.action_obj != NONE {
            try_action_attr(spec.action_obj, "type").unwrap_or(spec.type_fn)
        } else {
            spec.type_fn
        };
        if type_fn == NONE {
            return Ok(raw);
        }
        // `FileType` markers open the file with the recorded mode.
        if let Some(pairs) = value::as_namespace(type_fn) {
            if let Some((_, mode)) = pairs.iter().find(|(name, _)| name.as_str() == FILE_TYPE) {
                let mode = *mode;
                let get = |key: &str, fallback: i64| {
                    pairs
                        .iter()
                        .find(|(name, _)| name.as_str() == key)
                        .map(|(_, item)| *item)
                        .unwrap_or(fallback)
                };
                let opened = file_type_open(
                    raw,
                    mode,
                    get("__argparse_file_bufsize__", tagged_int(-1)),
                    get("__argparse_file_encoding__", NONE),
                    get("__argparse_file_errors__", NONE),
                );
                if exc::pending() {
                    let detail = pending_message();
                    exc::clear();
                    return Err(self.fail(
                        VALUE_ERROR,
                        &format!("argument {}: {detail}", self.action_name(spec)),
                    ));
                }
                return Ok(opened);
            }
        }
        if !is_callable(type_fn) {
            // A TypeError, not an ArgumentError: `_get_value` checks the
            // callable before attempting the conversion.
            return Err(type_error(&format!(
                "{} is not callable",
                value::repr(type_fn)
            )));
        }
        let argv = [raw];
        let converted = builtins::call(type_fn, 1, argv.as_ptr());
        if exc::pending() {
            let pending = exc::pending_value();
            let tag = exc::pending_tag();
            if tag == i64::from(TYPE_ERROR) || tag == i64::from(VALUE_ERROR) {
                exc::clear();
                let name = type_display_name(type_fn);
                return Err(self.fail(
                    VALUE_ERROR,
                    &format!(
                        "argument {}: invalid {} value: {}",
                        self.action_name(spec),
                        name,
                        value::repr(raw)
                    ),
                ));
            }
            if value::as_exc_instance(pending)
                .is_some_and(|state| state.class == argument_type_error_class())
            {
                let detail = pending_message();
                exc::clear();
                return Err(self.fail(
                    VALUE_ERROR,
                    &format!("argument {}: {detail}", self.action_name(spec)),
                ));
            }
            // Any other exception propagates unchanged.
            return Err(NONE);
        }
        Ok(converted)
    }

    fn action_name(&self, spec: &ArgSpec) -> String {
        if !spec.positional && !spec.flags.is_empty() {
            return spec.flags.join("/");
        }
        if let Some(parts) = &spec.metavar_parts {
            return match spec.nargs {
                Nargs::ZeroOrMore | Nargs::OneOrMore if parts.len() >= 2 => {
                    format!("{}[, {}]", parts[0], parts[1])
                }
                _ => parts.join(", "),
            };
        }
        if let Some(metavar) = &spec.metavar {
            return metavar.clone();
        }
        spec.dest.clone()
    }

    fn check_choices(&self, spec: &ArgSpec, candidate: i64) -> Result<(), i64> {
        let Some(choices) = &spec.choices else {
            return Ok(());
        };
        if choices
            .iter()
            .any(|choice| container::equals(*choice, candidate))
        {
            return Ok(());
        }
        // The displayed choices are `repr(str(choice))`, matching CPython.
        let rendered: Vec<String> = choices
            .iter()
            .map(|choice| value::repr(text_value(&str_choice(*choice))))
            .collect();
        let mut message = format!(
            "argument {}: invalid choice: {}",
            self.action_name(spec),
            value::repr(candidate)
        );
        if self.view.suggest_on_error && !choices.is_empty() {
            if let Some(text) = value::as_str(candidate) {
                let names: Option<Vec<String>> = choices
                    .iter()
                    .map(|choice| value::as_str(*choice).map(str::to_string))
                    .collect();
                if let Some(names) = names {
                    if let Some(close) = closest_match(text, &names) {
                        message.push_str(&format!(", maybe you meant '{close}'?"));
                    }
                }
            }
        }
        message.push_str(&format!(" (choose from {})", rendered.join(", ")));
        Err(self.fail(VALUE_ERROR, &message))
    }

    /// Applies one occurrence of an optional argument.
    fn apply_option(
        &mut self,
        index: usize,
        matched_flag: Option<&str>,
        raw: &[i64],
    ) -> Result<(), i64> {
        let spec = self.view.options[index].clone();
        if spec.deprecated {
            let option = matched_flag
                .map(str::to_string)
                .or_else(|| spec.flags.first().cloned())
                .unwrap_or_default();
            self.warn_deprecated(
                &option,
                format!("option '{option}' is deprecated"),
            );
        }
        // Mutually exclusive check.
        if let Some(group) = self.view.groups.get(spec.group) {
            if group.mutex && spec.group < self.group_hit.len() {
                let name = self.action_name(&spec);
                if let Some(previous) = self.group_hit[spec.group] {
                    if previous != index {
                        let previous_name = self.action_name(&self.view.options[previous]);
                        return Err(self.fail(
                            RUNTIME_ERROR,
                            &format!("argument {name}: not allowed with argument {previous_name}"),
                        ));
                    }
                }
                self.group_hit[spec.group] = Some(index);
            }
        }
        self.seen[index] = true;

        // A user-defined/registered action runs `__call__(parser, namespace,
        // values, option_string)` and writes into the namespace it receives;
        // those attributes are merged into the parse result afterwards.
        if spec.custom_action != NONE {
            let values = match self.converted_value(&spec, raw)? {
                Some(value) => value,
                None => spec.const_value,
            };
            self.root(values);
            let option = matched_flag.map_or(NONE, text_value);
            self.invoke_custom(&spec, values, option)?;
            return Ok(());
        }

        match spec.action {
            ActionKind::StoreTrue => {
                self.values[index] = Some(value::TRUE);
                return Ok(());
            }
            ActionKind::StoreFalse => {
                self.values[index] = Some(value::FALSE);
                return Ok(());
            }
            ActionKind::BooleanOptional => {
                let negated = matched_flag.is_some_and(|flag| {
                    spec.negative_flags.iter().any(|negative| negative == flag)
                });
                self.values[index] = Some(if negated { value::FALSE } else { value::TRUE });
                return Ok(());
            }
            ActionKind::StoreConst => {
                self.values[index] = Some(spec.const_value);
                return Ok(());
            }
            ActionKind::Count => {
                let current = self.values[index].and_then(value::as_integer).unwrap_or(0);
                let next = current.saturating_add(1);
                let next = tagged_int(next);
                self.values[index] = Some(next);
                return Ok(());
            }
            ActionKind::Help => {
                print_help(self.parser);
                if self.view.test_mode {
                    self.help_requested = true;
                    return Ok(());
                }
                // CPython's `_HelpAction` calls `parser.exit()`, which routes
                // through `_sys.exit` (patchable by `unittest.mock`).
                exit_method(self.parser, &[], &[]);
                if exc::pending() {
                    return Err(NONE);
                }
                self.help_requested = true;
                return Ok(());
            }
            ActionKind::Version => {
                let text = spec.version.replace("%(prog)s", &self.view.prog);
                write_stream("stdout", &format!("{text}\n"));
                exit_method(self.parser, &[], &[]);
                if exc::pending() {
                    return Err(NONE);
                }
                self.help_requested = true;
                return Ok(());
            }
            ActionKind::Append | ActionKind::AppendConst => {
                let item = if spec.action == ActionKind::AppendConst {
                    spec.const_value
                } else {
                    match self.converted_value(&spec, raw)? {
                        Some(value) => value,
                        None => spec.const_value,
                    }
                };
                self.root(item);
                let current = self.values[index];
                if let Some(list) = current {
                    if value::as_list(list).is_some() {
                        if let Some(mut items) = value::list_items_mut(list) {
                            items.push(item);
                            crate::heap::write_barrier_edge(list, item);
                        }
                        self.values[index] = Some(list);
                        return Ok(());
                    }
                }
                let list = value::list_new(vec![item]);
                self.root(list);
                self.values[index] = Some(list);
                return Ok(());
            }
            ActionKind::Store => {}
        }

        let value = self.converted_value(&spec, raw)?;
        let value = match value {
            Some(value) => value,
            None => spec.const_value,
        };
        self.root(value);
        self.values[index] = Some(value);
        Ok(())
    }

    /// Converts the raw operand list of `spec`, returning `None` when `?`
    /// was supplied without a value (the caller uses `const`).
    fn converted_value(&self, spec: &ArgSpec, raw: &[i64]) -> Result<Option<i64>, i64> {
        match spec.nargs {
            Nargs::Single => {
                let Some(first) = raw.first().copied() else {
                    return Err(self.fail(
                        RUNTIME_ERROR,
                        &format!("argument {}: expected one argument", self.action_name(spec)),
                    ));
                };
                let converted = self.convert(spec, first)?;
                self.check_choices(spec, converted)?;
                Ok(Some(converted))
            }
            Nargs::Optional => match raw.first().copied() {
                None => Ok(None),
                Some(first) => {
                    let converted = self.convert(spec, first)?;
                    self.check_choices(spec, converted)?;
                    Ok(Some(converted))
                }
            },
            Nargs::Exact(count) => {
                if raw.len() != count {
                    return Err(self.fail(
                        RUNTIME_ERROR,
                        &format!(
                            "argument {}: expected {} argument(s)",
                            self.action_name(spec),
                            count
                        ),
                    ));
                }
                let mut converted = Vec::with_capacity(count);
                for &item in raw {
                    let value = self.convert(spec, item)?;
                    self.check_choices(spec, value)?;
                    self.root(value);
                    converted.push(value);
                }
                Ok(Some(value::list_new(converted)))
            }
            Nargs::Remainder | Nargs::Parser => {
                let mut converted = Vec::with_capacity(raw.len());
                for &item in raw {
                    let value = self.convert(spec, item)?;
                    self.check_choices(spec, value)?;
                    self.root(value);
                    converted.push(value);
                }
                Ok(Some(value::list_new(converted)))
            }
            Nargs::ZeroOrMore | Nargs::OneOrMore => {
                let minimum = usize::from(spec.nargs == Nargs::OneOrMore);
                if raw.len() < minimum {
                    return Err(self.fail(
                        RUNTIME_ERROR,
                        &format!(
                            "argument {}: expected at least one argument",
                            self.action_name(spec)
                        ),
                    ));
                }
                let mut converted = Vec::with_capacity(raw.len());
                for &item in raw {
                    let value = self.convert(spec, item)?;
                    self.check_choices(spec, value)?;
                    self.root(value);
                    converted.push(value);
                }
                Ok(Some(value::list_new(converted)))
            }
        }
    }

    /// Applies one positional occurrence.
    fn apply_positional(&mut self, index: usize, raw: &[i64]) -> Result<(), i64> {
        let spec = self.view.options[index].clone();
        if spec.deprecated && !raw.is_empty() {
            self.warn_deprecated(
                &spec.dest,
                format!("argument '{}' is deprecated", spec.dest),
            );
        }
        if let Some(group) = self.view.groups.get(spec.group) {
            if group.mutex && spec.group < self.group_hit.len() {
                let name = self.action_name(&spec);
                if let Some(previous) = self.group_hit[spec.group] {
                    if previous != index {
                        let previous_name = self.action_name(&self.view.options[previous]);
                        return Err(self.fail(
                            RUNTIME_ERROR,
                            &format!("argument {name}: not allowed with argument {previous_name}"),
                        ));
                    }
                }
                self.group_hit[spec.group] = Some(index);
            }
        }
        self.seen[index] = true;
        if spec.custom_action != NONE {
            let values = if raw.is_empty() {
                if spec.nargs == Nargs::ZeroOrMore && spec.default == NONE {
                    let empty = value::list_new(Vec::new());
                    self.root(empty);
                    empty
                } else {
                    spec.default
                }
            } else {
                match self.converted_value(&spec, raw)? {
                    Some(value) => value,
                    None => spec.const_value,
                }
            };
            self.root(values);
            self.invoke_custom(&spec, values, NONE)?;
            return Ok(());
        }
        if matches!(
            spec.nargs,
            Nargs::ZeroOrMore
                | Nargs::OneOrMore
                | Nargs::Exact(_)
                | Nargs::Remainder
                | Nargs::Parser
        ) {
            let mut converted = Vec::with_capacity(raw.len());
            for &item in raw {
                let value = self.convert(&spec, item)?;
                self.check_choices(&spec, value)?;
                self.root(value);
                converted.push(value);
            }
            let list = value::list_new(converted);
            self.root(list);
            self.values[index] = Some(list);
            return Ok(());
        }
        if raw.is_empty() {
            return Ok(());
        }
        let value = self.convert(&spec, raw[0])?;
        self.check_choices(&spec, value)?;
        self.root(value);
        self.values[index] = Some(value);
        Ok(())
    }
}

fn pending_message() -> String {
    let pending = exc::pending_value();
    let text = value::to_string(pending);
    if text.is_empty() {
        value::repr(pending)
    } else {
        text
    }
}

/// Removes CPython's first `--` marker from a positional slice when it falls
/// inside `[start, start + raw.len())`.
fn strip_terminator(terminator: Option<usize>, start: usize, raw: &[i64]) -> Vec<i64> {
    match terminator {
        Some(position) if position >= start && position - start < raw.len() => {
            let mut values = raw.to_vec();
            values.remove(position - start);
            values
        }
        _ => raw.to_vec(),
    }
}

fn note_option_like(text: &str, view: &View) -> bool {
    if text == "--" {
        return false;
    }
    let Some(first) = text.chars().next() else {
        return false;
    };
    if !view.prefix_chars.contains(first) {
        return false;
    }
    if text.len() == 1 {
        return false;
    }
    if first == '-' && negative_number_allowed(view) && is_negative_number(text) {
        return false;
    }
    true
}

/// `difflib.get_close_matches(word, candidates, n=1)` with the default 0.6
/// cutoff: the candidate whose longest common subsequence gives the highest
/// `2*M / (len(a)+len(b))` similarity.
fn closest_match(word: &str, candidates: &[String]) -> Option<String> {
    let source: Vec<char> = word.chars().collect();
    let mut best: Option<(f64, &String)> = None;
    for candidate in candidates {
        let target: Vec<char> = candidate.chars().collect();
        if source.is_empty() && target.is_empty() {
            continue;
        }
        let mut previous = vec![0usize; target.len() + 1];
        let mut current = vec![0usize; target.len() + 1];
        for &left in &source {
            for (index, &right) in target.iter().enumerate() {
                current[index + 1] = if left == right {
                    previous[index] + 1
                } else {
                    current[index].max(previous[index + 1])
                };
            }
            std::mem::swap(&mut previous, &mut current);
            current.fill(0);
        }
        let matched = previous[target.len()];
        let ratio = 2.0 * matched as f64 / (source.len() + target.len()) as f64;
        if ratio >= 0.6 && best.is_none_or(|(score, _)| ratio > score) {
            best = Some((ratio, candidate));
        }
    }
    best.map(|(_, candidate)| candidate.clone())
}

fn is_negative_number(text: &str) -> bool {
    text.len() > 1
        && text.starts_with('-')
        && text[1..].chars().next().is_some_and(|c| c.is_ascii_digit())
        && text.parse::<f64>().is_ok()
}

fn negative_number_allowed(view: &View) -> bool {
    !view.options.iter().any(|spec| {
        !spec.positional
            && spec.flags.iter().any(|flag| {
                flag.starts_with('-')
                    && flag[1..].chars().next().is_some_and(|c| c.is_ascii_digit())
            })
    })
}

/// Expands `@file`-style tokens when `fromfile_prefix_chars` was configured.
fn expand_fromfile(
    parser: i64,
    view: &View,
    tokens: &[i64],
    roots: i64,
) -> Result<Vec<i64>, i64> {
    let Some(chars) = &view.fromfile_prefix_chars else {
        return Ok(tokens.to_vec());
    };
    let mut out = Vec::with_capacity(tokens.len());
    for &token in tokens {
        let Some(text) = value::as_str(token) else {
            out.push(token);
            continue;
        };
        let Some(first) = text.chars().next() else {
            out.push(token);
            continue;
        };
        if !chars.contains(first) || text.len() == 1 {
            out.push(token);
            continue;
        }
        let path = &text[text
            .char_indices()
            .nth(1)
            .map(|(index, _)| index)
            .unwrap_or(1)..];
        match std::fs::read_to_string(path) {
            Ok(content) => {
                for line in content.lines() {
                    let item = value::str_alloc(line.to_string());
                    root_value(roots, item);
                    out.push(item);
                }
            }
            Err(error) => {
                // Match Python's OSError text (`No such file or directory:
                // 'path'`) instead of Rust's `path: message (os error N)`.
                let message = match error.kind() {
                    std::io::ErrorKind::NotFound => {
                        format!("No such file or directory: '{path}'")
                    }
                    std::io::ErrorKind::PermissionDenied => {
                        format!("Permission denied: '{path}'")
                    }
                    _ => format!("{path}: {error}"),
                };
                return Err(fail(parser, view, RUNTIME_ERROR, &message));
            }
        }
    }
    Ok(out)
}

#[allow(clippy::type_complexity)]
fn parse_tokens(
    parser: i64,
    view: &View,
    tokens: &[i64],
    roots: i64,
    existing: &std::collections::HashSet<String>,
    intermixed: bool,
) -> Result<(Vec<(String, i64)>, Vec<i64>), i64> {
    // Re-root the caller's tokens so a collection during conversion keeps
    // them alive even when the caller's list is temporary.
    let expanded = expand_fromfile(parser, view, tokens, roots)?;
    for &token in expanded.iter() {
        root_value(roots, token);
    }
    let tokens = expanded.as_slice();
    // Intermixed parsing first consumes every known optional (with its
    // operands) and then feeds the remaining tokens to the positionals.
    let (ordered, intermixed_extras) = if intermixed {
        intermixed_tokens(parser, view, tokens, roots)?
    } else {
        (Vec::new(), Vec::new())
    };
    let tokens = if intermixed {
        ordered.as_slice()
    } else {
        tokens
    };
    // CPython builds the arg-string pattern up front: the first `--` is the
    // sole terminator marker and every token after it is an ordinary
    // positional argument. Recording it before the scan lets the lookahead
    // collectors below know where option recognition stops.
    let terminator = tokens
        .iter()
        .position(|token| value::as_str(*token) == Some("--"));
    // CPython seeds the parse namespace with every action/parser default
    // before scanning; custom actions observe those attributes.
    let mut seed_pairs: Vec<(String, i64)> = Vec::new();
    for spec in &view.options {
        if matches!(spec.action, ActionKind::Help | ActionKind::Version) {
            continue;
        }
        if value::as_str(spec.default) == Some(SUPPRESS) {
            continue;
        }
        upsert(&mut seed_pairs, &spec.dest, spec.default);
    }
    for (name, value) in &view.defaults {
        if !seed_pairs.iter().any(|(key, _)| key == name) {
            seed_pairs.push((name.clone(), *value));
        }
    }
    if let Some(subparsers) = &view.subparsers {
        if let Some(dest) = &subparsers.dest {
            if !seed_pairs.iter().any(|(key, _)| key == dest) {
                seed_pairs.push((dest.clone(), NONE));
            }
        }
    }
    let mut scan = Scan {
        view,
        parser,
        roots,
        values: vec![None; view.options.len()],
        seen: vec![false; view.options.len()],
        group_hit: vec![None; view.groups.len()],
        extras: Vec::new(),
        help_requested: false,
        subcommand: None,
        child_pairs: Vec::new(),
        terminator,
        warned: Vec::new(),
        custom_pairs: Vec::new(),
        seed_pairs,
    };

    let positionals: Vec<usize> = view
        .options
        .iter()
        .enumerate()
        .filter(|(_, spec)| spec.positional)
        .map(|(index, _)| index)
        .collect();
    let mut position = 0usize;
    let mut index = 0usize;

    while index < tokens.len() {
        let token = tokens[index];
        let Some(text) = value::as_str(token).map(str::to_string) else {
            return Err(type_error("parse_args() arguments must be str"));
        };

        // The first `--` terminates option parsing but stays in the token
        // stream: CPython's argument pattern still lets positional matching
        // consume it (and strips it afterwards unless the action is
        // REMAINDER).
        let is_terminator = terminator == Some(index);
        // CPython marks every token after the first `--` as a positional
        // argument even when it looks like an option.
        let after_terminator = terminator.is_some_and(|stop| index > stop);

        if !is_terminator && !after_terminator && note_option_like(&text, view) {
            match handle_option(&mut scan, tokens, index)? {
                OptionStep::Consumed(next) => {
                    index = next;
                    if scan.help_requested {
                        break;
                    }
                    continue;
                }
                OptionStep::Unknown => {
                    scan.extras.push(token);
                    index += 1;
                    continue;
                }
            }
        }

        // Positional token.
        if position >= positionals.len() {
            if let Some(subparsers) = view.subparsers.clone() {
                // A `--` before the command is a PARSER marker, which CPython
                // removes from the positional slice.
                if is_terminator {
                    index += 1;
                    continue;
                }
                let Some(entry) = subparsers.find(&text).cloned() else {
                    let choices: Vec<String> = subparsers
                        .choices()
                        .iter()
                        .map(|name| format!("'{name}'"))
                        .collect();
                    let label = subparsers
                        .dest
                        .clone()
                        .or_else(|| subparsers.metavar.clone())
                        .unwrap_or_else(|| subparsers.choices_metavar());
                    let mut message = format!(
                        "argument {label}: invalid choice: '{}'",
                        text
                    );
                    if view.suggest_on_error {
                        let names = subparsers.choices();
                        if let Some(close) = closest_match(&text, &names) {
                            message.push_str(&format!(", maybe you meant '{close}'?"));
                        }
                    }
                    message.push_str(&format!(" (choose from {})", choices.join(", ")));
                    return Err(scan.fail(VALUE_ERROR, &message));
                };
                if entry.deprecated {
                    scan.warn_deprecated(
                        &format!("command:{text}"),
                        format!("command '{text}' is deprecated"),
                    );
                }
                let child_view = match view_of(entry.parser) {
                    Some(child_view) => child_view,
                    None => return Err(attribute_error("add_parser")),
                };
                let (pairs, extras) =
                    parse_child(entry.parser, &child_view, &tokens[index + 1..], scan.roots)?;
                for (_, item) in &pairs {
                    root_value(scan.roots, *item);
                }
                for &item in &extras {
                    root_value(scan.roots, item);
                }
                scan.child_pairs = pairs;
                scan.extras.extend(extras);
                scan.subcommand = Some(text);
                break;
            }
            scan.extras.push(token);
            index += 1;
            continue;
        }

        let spec_index = positionals[position];
        let spec = view.options[spec_index].clone();
        match spec.nargs {
            Nargs::Single | Nargs::Optional => {
                if is_terminator {
                    // `--` alone does not satisfy a required single value;
                    // `?` treats it as present without a value.
                    if spec.nargs == Nargs::Single {
                        if index + 1 >= tokens.len() {
                            break;
                        }
                        scan.apply_positional(spec_index, &tokens[index + 1..index + 2])?;
                        position += 1;
                        index += 2;
                    } else {
                        scan.apply_positional(spec_index, &[])?;
                        position += 1;
                        index += 1;
                    }
                } else {
                    scan.apply_positional(spec_index, &[token])?;
                    position += 1;
                    index += 1;
                    // CPython's `(-*A-*)`/`(-*A?-*)` patterns swallow a
                    // `--` that immediately follows the value.
                    if scan.terminator == Some(index) {
                        index += 1;
                    }
                }
            }
            Nargs::Exact(count) => {
                let mut raw = Vec::with_capacity(count);
                let mut cursor = index;
                while raw.len() < count && cursor < tokens.len() {
                    let candidate = tokens[cursor];
                    let candidate_text = value::as_str(candidate).unwrap_or("");
                    if terminator == Some(cursor) {
                        cursor += 1;
                        continue;
                    }
                    if terminator.is_none_or(|stop| cursor < stop)
                        && note_option_like(candidate_text, view)
                    {
                        break;
                    }
                    raw.push(candidate);
                    cursor += 1;
                }
                if raw.len() != count {
                    return Err(scan.fail(
                        RUNTIME_ERROR,
                        &format!(
                            "the following arguments are required: {}",
                            scan.action_name(&spec)
                        ),
                    ));
                }
                scan.apply_positional(spec_index, &raw)?;
                position += 1;
                index = cursor;
                if terminator == Some(index) {
                    index += 1;
                }
            }
            Nargs::Remainder | Nargs::Parser => {
                let mut raw = tokens[index..].to_vec();
                if spec.nargs == Nargs::Parser && terminator == Some(index) && !raw.is_empty() {
                    raw.remove(0);
                }
                scan.apply_positional(spec_index, &raw)?;
                position += 1;
                index = tokens.len();
            }
            Nargs::ZeroOrMore | Nargs::OneOrMore => {
                let minimum = usize::from(spec.nargs == Nargs::OneOrMore);
                let reserve = minimum_required_after(view, &positionals, position + 1);
                let mut raw = Vec::new();
                while index + raw.len() < tokens.len() {
                    let candidate_index = index + raw.len();
                    let candidate = tokens[candidate_index];
                    let candidate_text = value::as_str(candidate).unwrap_or("");
                    if terminator.is_none_or(|stop| candidate_index < stop)
                        && note_option_like(candidate_text, view)
                    {
                        break;
                    }
                    raw.push(candidate);
                }
                let take = if reserve == 0 {
                    raw.len()
                } else {
                    raw.len().saturating_sub(reserve)
                };
                let take = take.max(minimum);
                if raw.len() < take {
                    return Err(scan.fail(
                        RUNTIME_ERROR,
                        &format!(
                            "the following arguments are required: {}",
                            scan.action_name(&spec)
                        ),
                    ));
                }
                let collected = raw[..take.min(raw.len())].to_vec();
                let applied = strip_terminator(scan.terminator, index, &collected);
                if minimum == 1 && applied.is_empty() {
                    return Err(scan.fail(
                        RUNTIME_ERROR,
                        &format!(
                            "the following arguments are required: {}",
                            scan.action_name(&spec)
                        ),
                    ));
                }
                scan.apply_positional(spec_index, &applied)?;
                position += 1;
                index += collected.len();
            }
        }
    }

    // Required actions.
    if !scan.help_requested {
        let mut missing: Vec<String> = Vec::new();
        for (index, spec) in view.options.iter().enumerate() {
            if scan.seen[index] {
                continue;
            }
            if spec.required {
                missing.push(scan.action_name(spec));
            }
        }
        if !missing.is_empty() {
            return Err(scan.fail(
                RUNTIME_ERROR,
                &format!(
                    "the following arguments are required: {}",
                    missing.join(", ")
                ),
            ));
        }
        for (group_index, group) in view.groups.iter().enumerate() {
            if !group.mutex || !group.required || scan.group_hit[group_index].is_some() {
                continue;
            }
            let names: Vec<String> = group
                .members
                .iter()
                .map(|index| scan.action_name(&view.options[*index]))
                .collect();
            return Err(scan.fail(
                RUNTIME_ERROR,
                &format!("one of the arguments {} is required", names.join(" ")),
            ));
        }
        if let Some(subparsers) = &view.subparsers {
            if subparsers.required && scan.subcommand.is_none() {
                let label = match &subparsers.dest {
                    Some(dest) => dest.clone(),
                    None => subparsers
                        .metavar
                        .clone()
                        .unwrap_or_else(|| subparsers.choices_metavar()),
                };
                return Err(scan.fail(
                    RUNTIME_ERROR,
                    &format!("the following arguments are required: {label}"),
                ));
            }
        }
    }

    // Build the result pairs: parsed values, defaults, then subparser values.
    let test_mode_help = scan.help_requested && view.test_mode;
    let mut pairs: Vec<(String, i64)> = Vec::new();
    if test_mode_help {
        pairs.push(("_help".to_string(), value::TRUE));
        return Ok((pairs, scan.extras));
    }
    for (index, spec) in view.options.iter().enumerate() {
        if spec.action == ActionKind::Help || spec.action == ActionKind::Version {
            continue;
        }
        if let Some(parsed) = scan.values[index] {
            upsert(&mut pairs, &spec.dest, parsed);
            continue;
        }
        if spec.custom_action != NONE && scan.seen[index] {
            // The custom action wrote its own attribute(s); its default must
            // not overwrite them (defaults are installed before actions run).
            continue;
        }
        // CPython only fills a default when the namespace does not already
        // carry an attribute of that name.
        if existing.contains(&spec.dest) {
            continue;
        }
        if value::as_str(spec.default) == Some(SUPPRESS) {
            continue;
        }
        let default = if spec.default != NONE {
            spec.default
        } else if spec.nargs == Nargs::ZeroOrMore && spec.positional {
            let empty = value::list_new(Vec::new());
            root_value(scan.roots, empty);
            empty
        } else {
            NONE
        };
        // String defaults are passed through `type` exactly once, and only
        // when the action was not supplied (CPython converts them during
        // `_parse_known_args`).
        let default = if spec.type_fn != NONE && value::as_str(default).is_some() {
            scan.convert(spec, default)?
        } else {
            default
        };
        upsert(&mut pairs, &spec.dest, default);
    }
    if let Some(subparsers) = &view.subparsers {
        if let Some(dest) = &subparsers.dest {
            if !existing.contains(dest) {
                let value = match &scan.subcommand {
                    Some(command) => text_value(command),
                    None => NONE,
                };
                if value != NONE {
                    root_value(scan.roots, value);
                }
                upsert(&mut pairs, dest, value);
            }
        }
    }
    for (name, value) in &view.defaults {
        if existing.contains(name) || pairs.iter().any(|(key, _)| key == name) {
            continue;
        }
        pairs.push((name.clone(), *value));
    }
    for (name, value) in &scan.custom_pairs {
        upsert(&mut pairs, name, *value);
    }
    for (name, value) in &scan.child_pairs {
        upsert(&mut pairs, name, *value);
    }
    // CPython's intermixed pass keeps unknown options ahead of the leftover
    // positionals, in their original relative order.
    let mut extras = intermixed_extras;
    extras.extend(scan.extras);
    Ok((pairs, extras))
}

/// Splits tokens for `parse_intermixed_args`: known optionals (and the
/// operands they consume) first, then the remaining positional tokens.
/// Unknown option-like tokens become extras.
fn intermixed_tokens(
    parser: i64,
    view: &View,
    tokens: &[i64],
    roots: i64,
) -> Result<(Vec<i64>, Vec<i64>), i64> {
    let scan = Scan {
        view,
        parser,
        roots,
        values: vec![None; view.options.len()],
        seen: vec![false; view.options.len()],
        group_hit: vec![None; view.groups.len()],
        extras: Vec::new(),
        help_requested: false,
        subcommand: None,
        child_pairs: Vec::new(),
        terminator: None,
        warned: Vec::new(),
        custom_pairs: Vec::new(),
        seed_pairs: Vec::new(),
    };
    let mut option_tokens = Vec::new();
    let mut positional_tokens = Vec::new();
    let mut extras = Vec::new();
    let mut index = 0usize;
    while index < tokens.len() {
        let token = tokens[index];
        let Some(text) = value::as_str(token) else {
            return Err(type_error("parse_args() arguments must be str"));
        };
        if text == "--" {
            positional_tokens.extend_from_slice(&tokens[index..]);
            break;
        }
        if !note_option_like(text, view) {
            positional_tokens.push(token);
            index += 1;
            continue;
        }
        let (name, inline) = match text.split_once('=') {
            Some((name, _)) => (name, true),
            None => (text, false),
        };
        match lookup_option_checked(&scan, name, text)? {
            None => {
                extras.push(token);
                index += 1;
            }
            Some(spec_index) => {
                let spec = &view.options[spec_index];
                option_tokens.push(token);
                index += 1;
                if spec.action.takes_no_value() || inline {
                    continue;
                }
                match spec.nargs {
                    Nargs::Single
                    | Nargs::Optional
                    | Nargs::Exact(_)
                    | Nargs::ZeroOrMore
                    | Nargs::OneOrMore => {
                        let (raw, consumed) =
                            collect_operands(&scan, spec, tokens, index, Some(name))?;
                        option_tokens.extend(raw);
                        index += consumed;
                    }
                    Nargs::Remainder | Nargs::Parser => {
                        return Err(type_error(
                            "parse_intermixed_args: positional arg with nargs=A...",
                        ));
                    }
                }
            }
        }
    }
    option_tokens.extend(positional_tokens);
    Ok((option_tokens, extras))
}

/// Parses a child parser over the remaining tokens.
#[allow(clippy::type_complexity)]
fn parse_child(
    parser: i64,
    view: &View,
    tokens: &[i64],
    roots: i64,
) -> Result<(Vec<(String, i64)>, Vec<i64>), i64> {
    for &token in tokens {
        root_value(roots, token);
    }
    // A subparser always parses into a fresh namespace, so its defaults are
    // applied (and later copied over the parent's namespace).
    let existing = std::collections::HashSet::new();
    let (pairs, extras) = parse_tokens(parser, view, tokens, roots, &existing, false)?;
    Ok((pairs, extras))
}

fn view_of(parser: i64) -> Option<View> {
    view(parser)
}

/// Minimum number of tokens the positional specs after `from` require.
fn minimum_required_after(view: &View, positionals: &[usize], from: usize) -> usize {
    let mut total = 0usize;
    for &index in &positionals[from.min(positionals.len())..] {
        total += match view.options[index].nargs {
            Nargs::Single | Nargs::Optional => 1,
            Nargs::OneOrMore => 1,
            Nargs::Exact(count) => count,
            Nargs::ZeroOrMore | Nargs::Remainder | Nargs::Parser => 0,
        };
    }
    if view.subparsers.is_some() {
        total += 1;
    }
    total
}

enum OptionStep {
    Consumed(usize),
    Unknown,
}

/// Handles the option token at `index`, returning the next token index.
fn handle_option(scan: &mut Scan<'_>, tokens: &[i64], index: usize) -> Result<OptionStep, i64> {
    let view = scan.view;
    let text = value::as_str(tokens[index]).unwrap_or("");
    let (name, inline) = match text.split_once('=') {
        Some((name, inline)) => (name, Some(inline.to_string())),
        None => (text, None),
    };

    if let Some(spec_index) = lookup_option_checked(scan, name, text)? {
        let spec = view.options[spec_index].clone();
        if spec.action.takes_no_value() {
            if let Some(inline) = &inline {
                return Err(scan.fail(
                    VALUE_ERROR,
                    &format!(
                        "argument {}: ignored explicit argument '{inline}'",
                        scan.action_name(&spec)
                    ),
                ));
            }
            scan.apply_option(spec_index, Some(name), &[])?;
            return Ok(OptionStep::Consumed(index + 1));
        }
        if let Some(inline) = &inline {
            // CPython matches an explicit `--opt=value` against the pattern
            // for a single 'A' token: every action accepts it except an
            // exact count other than one.
            if matches!(spec.nargs, Nargs::Exact(count) if count != 1) {
                return Err(scan.fail(
                    VALUE_ERROR,
                    &format!(
                        "argument {}: ignored explicit argument '{inline}'",
                        scan.action_name(&spec)
                    ),
                ));
            }
            let raw = text_value(inline);
            scan.root(raw);
            scan.apply_option(spec_index, Some(name), &[raw])?;
            return Ok(OptionStep::Consumed(index + 1));
        }
        let (raw, consumed) = collect_operands(scan, &spec, tokens, index + 1, Some(name))?;
        scan.apply_option(spec_index, Some(name), &raw)?;
        return Ok(OptionStep::Consumed(index + 1 + consumed));
    }

    // Short option cluster (`-abc`). The whole token is scanned even when it
    // contains `=`: CPython's short-option tuples keep the text after the
    // first two characters as the explicit argument (`-ku=nknown` is `-k`
    // plus the extra `-u=nknown`), and the later characters can reopen the
    // parse (`-kn=ew` is `-k`, then `-n` with explicit `=ew`).
    if let Some(step) = handle_cluster(scan, tokens, index)? {
        return Ok(step);
    }
    Ok(OptionStep::Unknown)
}

/// Abbreviation-aware lookup that reports ambiguity through the scanner.
fn lookup_option_checked(
    scan: &Scan<'_>,
    name: &str,
    display: &str,
) -> Result<Option<usize>, i64> {
    let view = scan.view;
    if let Some(index) = view.options.iter().position(|spec| {
        !spec.positional
            && (spec.flags.iter().any(|flag| flag == name)
                || spec.negative_flags.iter().any(|flag| flag == name))
    }) {
        return Ok(Some(index));
    }
    if !view.allow_abbrev || !is_long_flag(name, &view.prefix_chars) {
        return Ok(None);
    }
    let mut matches: Vec<usize> = Vec::new();
    for (index, spec) in view.options.iter().enumerate() {
        if spec.positional {
            continue;
        }
        for flag in spec.flags.iter().chain(spec.negative_flags.iter()) {
            if flag.starts_with(name) && flag.len() > name.len() {
                matches.push(index);
                break;
            }
        }
    }
    match matches.len() {
        0 => Ok(None),
        1 => Ok(Some(matches[0])),
        _ => {
            let mut rendered = Vec::new();
            for index in &matches {
                let spec = &view.options[*index];
                for flag in spec.flags.iter().chain(spec.negative_flags.iter()) {
                    if flag.starts_with(name) && flag.len() > name.len() {
                        rendered.push(flag.clone());
                    }
                }
            }
            Err(scan.fail(
                RUNTIME_ERROR,
                &format!(
                    "ambiguous option: {display} could match {}",
                    rendered.join(", ")
                ),
            ))
        }
    }
}

/// Handles a short-option cluster such as `-vv` or `-ovalue`.
fn handle_cluster(
    scan: &mut Scan<'_>,
    tokens: &[i64],
    index: usize,
) -> Result<Option<OptionStep>, i64> {
    let view = scan.view;
    let text = value::as_str(tokens[index]).unwrap_or("");
    let mut chars = text.chars();
    let Some(prefix) = chars.next() else {
        return Ok(None);
    };
    if !view.prefix_chars.contains(prefix) {
        return Ok(None);
    }
    let rest: Vec<char> = chars.collect();
    if rest.len() < 2 {
        return Ok(None);
    }
    // A cluster may only consist of declared single-character options.
    for (position, character) in rest.iter().enumerate() {
        let flag = format!("{prefix}{character}");
        let Some(spec_index) = view.options.iter().position(|spec| {
            !spec.positional && spec.flags.iter().any(|existing| existing == &flag)
        }) else {
            // The first unknown character terminates the cluster; the rest of
            // the token becomes one unrecognized argument (`-ku` -> `-u`).
            let remainder: String = rest[position..].iter().collect();
            let extra = text_value(&format!("{prefix}{remainder}"));
            scan.root(extra);
            scan.extras.push(extra);
            return Ok(Some(OptionStep::Consumed(index + 1)));
        };
        let spec = view.options[spec_index].clone();
        let attached: String = rest[position + 1..].iter().collect();
        if spec.action.takes_no_value() {
            if let Some(explicit) = attached.strip_prefix('=') {
                return Err(scan.fail(
                    VALUE_ERROR,
                    &format!(
                        "argument {}: ignored explicit argument '{}'",
                        scan.action_name(&spec),
                        explicit
                    ),
                ));
            }
            if attached.starts_with(prefix) {
                return Err(scan.fail(
                    VALUE_ERROR,
                    &format!(
                        "argument {}: ignored explicit argument '{}'",
                        scan.action_name(&spec),
                        attached
                    ),
                ));
            }
            scan.apply_option(spec_index, Some(flag.as_str()), &[])?;
            continue;
        }
        if !attached.is_empty() {
            // CPython removes exactly one `=` when it reopens the parse,
            // so `-c==x` passes `=x` to the action.
            let attached = attached.strip_prefix('=').unwrap_or(&attached).to_string();
            let raw = text_value(&attached);
            scan.root(raw);
            scan.apply_option(spec_index, Some(flag.as_str()), &[raw])?;
            return Ok(Some(OptionStep::Consumed(index + 1)));
        }
        let (raw, consumed) =
            collect_operands(scan, &spec, tokens, index + 1, Some(flag.as_str()))?;
        scan.apply_option(spec_index, Some(flag.as_str()), &raw)?;
        return Ok(Some(OptionStep::Consumed(index + 1 + consumed)));
    }
    Ok(Some(OptionStep::Consumed(index + 1)))
}

/// Collects the operand tokens of `spec` starting at `start`.
fn collect_operands(
    scan: &Scan<'_>,
    spec: &ArgSpec,
    tokens: &[i64],
    start: usize,
    _flag: Option<&str>,
) -> Result<(Vec<i64>, usize), i64> {
    let view = scan.view;
    let label = scan.action_name(spec);
    let mut raw = Vec::new();
    let mut offset = 0usize;
    let mut take_next = || -> Option<i64> {
        if start + offset >= tokens.len() {
            return None;
        }
        let candidate = tokens[start + offset];
        let text = value::as_str(candidate).unwrap_or("");
        if text == "--" || note_option_like(text, view) {
            return None;
        }
        offset += 1;
        Some(candidate)
    };
    match spec.nargs {
        Nargs::Single => match take_next() {
            Some(token) => raw.push(token),
            None => {
                return Err(scan.fail(
                    RUNTIME_ERROR,
                    &format!("argument {label}: expected one argument"),
                ));
            }
        },
        Nargs::Optional => {
            if let Some(token) = take_next() {
                raw.push(token);
            }
        }
        Nargs::Exact(count) => {
            for _ in 0..count {
                match take_next() {
                    Some(token) => raw.push(token),
                    None => {
                        return Err(scan.fail(
                            RUNTIME_ERROR,
                            &format!("argument {label}: expected {count} argument(s)"),
                        ));
                    }
                }
            }
        }
        Nargs::Remainder | Nargs::Parser => {
            while start + offset < tokens.len() {
                raw.push(tokens[start + offset]);
                offset += 1;
            }
        }
        Nargs::ZeroOrMore | Nargs::OneOrMore => {
            while let Some(token) = take_next() {
                raw.push(token);
            }
            if spec.nargs == Nargs::OneOrMore && raw.is_empty() {
                return Err(scan.fail(
                    RUNTIME_ERROR,
                    &format!("argument {label}: expected at least one argument"),
                ));
            }
        }
    }
    Ok((raw, offset))
}

// -------------------------------------------------------------------------
// Help and usage rendering
// -------------------------------------------------------------------------

/// `str(choice)` for choice display. A scalar subclass (`StrEnum`, `IntEnum`)
/// whose `__str__` is the wrapped scalar's native slot renders as the payload:
/// the generic `to_string` path would otherwise invoke that slot unbound.
fn str_choice(value: i64) -> String {
    if let Some(payload) = value::scalar_payload(value) {
        let class = value::type_class(value);
        let scalar_slot = match value::class_lookup(class, "__str__") {
            Some(value::ClassEntry::Method(_, function)) => {
                value::function_native_name(function) == Some("__scalar_str__")
            }
            Some(value::ClassEntry::Attr(item)) => {
                value::function_native_name(item) == Some("__scalar_str__")
            }
            _ => false,
        };
        if scalar_slot {
            return value::to_string(payload);
        }
    }
    value::to_string(value)
}

fn metavar_for(view: &View, spec: &ArgSpec) -> String {
    if let Some(metavar) = &spec.metavar {
        return metavar.clone();
    }
    if let Some(choices) = &spec.choices {
        let rendered: Vec<String> = choices.iter().map(|choice| str_choice(*choice)).collect();
        return format!("{{{}}}", rendered.join(","));
    }
    if view.metavar_formatter() && spec.type_fn != NONE {
        if let Some(function) = value::as_function(spec.type_fn) {
            return function.name.clone();
        }
    }
    spec.dest.to_uppercase()
}

fn positional_metavar(view: &View, spec: &ArgSpec) -> String {
    if let Some(metavar) = &spec.metavar {
        return metavar.clone();
    }
    if let Some(choices) = &spec.choices {
        let rendered: Vec<String> = choices.iter().map(|choice| str_choice(*choice)).collect();
        return format!("{{{}}}", rendered.join(","));
    }
    if view.metavar_formatter() && spec.type_fn != NONE {
        if let Some(function) = value::as_function(spec.type_fn) {
            return function.name.clone();
        }
    }
    spec.dest.clone()
}

fn value_usage(spec: &ArgSpec, metavar: &str) -> String {
    match spec.nargs {
        Nargs::Single => metavar.to_string(),
        Nargs::Optional => format!("[{metavar}]"),
        Nargs::ZeroOrMore => match &spec.metavar_parts {
            Some(parts) if parts.len() == 1 => format!("[{} ...]", parts[0]),
            Some(parts) => format!("[{} [{} ...]]", parts[0], parts[1]),
            None => format!("[{metavar} ...]"),
        },
        Nargs::Remainder | Nargs::Parser => "...".to_string(),
        Nargs::OneOrMore => match &spec.metavar_parts {
            Some(parts) => format!("{} [{} ...]", parts[0], parts[1]),
            None => format!("{metavar} [{metavar} ...]"),
        },
        Nargs::Exact(count) => match &spec.metavar_parts {
            Some(parts) => parts.join(" "),
            None => vec![metavar; count].join(" "),
        },
    }
}

/// CPython's `_format_args` result for one positional argument.
fn positional_usage_text(view: &View, spec: &ArgSpec) -> String {
    let metavar = positional_metavar(view, spec);
    match spec.nargs {
        Nargs::Single => metavar,
        Nargs::Optional => format!("[{metavar}]"),
        Nargs::ZeroOrMore => match &spec.metavar_parts {
            Some(parts) => format!("[{} [{} ...]]", parts[0], parts[1]),
            None => format!("[{metavar} ...]"),
        },
        Nargs::Remainder | Nargs::Parser => "...".to_string(),
        Nargs::OneOrMore => match &spec.metavar_parts {
            Some(parts) => format!("{} [{} ...]", parts[0], parts[1]),
            None => format!("{metavar} [{metavar} ...]"),
        },
        Nargs::Exact(count) => match &spec.metavar_parts {
            Some(parts) => parts.join(" "),
            None => vec![metavar; count].join(" "),
        },
    }
}

/// ANSI style for an option spelling: CPython treats any string longer than
/// two characters as a long option.
fn option_style<'a>(palette: &'a Palette, flag: &str) -> &'a str {
    if flag.chars().count() > 2 {
        &palette.summary_long_option
    } else {
        &palette.summary_short_option
    }
}

/// One `_get_actions_usage_parts` entry, without the outer brackets that group
/// contexts add. `in_group` suppresses an optional's own brackets and strips a
/// positional's `[...]`; `group_required` mirrors a required mutex group.
fn summary_usage_part(
    view: &View,
    spec: &ArgSpec,
    palette: &Palette,
    in_group: bool,
    group_required: bool,
) -> String {
    if spec.positional {
        let mut text = positional_usage_text(view, spec);
        if in_group && text.starts_with('[') && text.ends_with(']') {
            text = text[1..text.len() - 1].to_string();
        }
        return palette.paint(&palette.summary_action, &text);
    }
    let first = spec.flags.first().cloned().unwrap_or_default();
    let style = option_style(palette, &first);
    let body = if spec.action.takes_no_value() {
        if spec.action == ActionKind::BooleanOptional {
            // `flags` already carries every positive/negative spelling in
            // CPython's interleaved order.
            let text = spec.flags.join(" | ");
            palette.paint(style, &text)
        } else {
            palette.paint(style, &first)
        }
    } else {
        let metavar = metavar_for(view, spec);
        let suffix = value_usage(spec, &metavar);
        format!(
            "{style}{first} {}{suffix}{}",
            palette.summary_label, palette.reset
        )
    };
    if spec.required || group_required || in_group {
        body
    } else {
        format!("[{body}]")
    }
}

fn format_usage_text(view: &View) -> String {
    // `format_usage` builds its own formatter, so a custom `formatter_class`
    // controls the wrap width exactly as it does for `format_help`.
    let mut resolved = view.clone();
    let layout = resolve_formatter_layout(&mut resolved);
    if exc::pending() {
        return String::new();
    }
    let palette = active_palette(resolved.color);
    format_usage_text_with(&resolved, &palette, layout.width)
}

/// Display width of a rendered fragment. ANSI SGR sequences emitted by
/// [`Palette::paint`] occupy no terminal columns, matching CPython's
/// `_decolor` before measuring a usage part.
fn display_width(text: &str) -> usize {
    let mut width = 0;
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.next() == Some('[') {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            width += 1;
        }
    }
    width
}

/// CPython's `get_lines` closure from `_format_usage`: greedily packs `parts`
/// into lines no wider than `text_width` display columns. Continuation lines
/// start with `indent` spaces; when `prefix` is given, line accounting starts
/// after the prefix and the first line is returned without the indent so the
/// caller can prepend the prefix.
fn wrap_usage_parts<'a, I>(
    parts: I,
    indent: usize,
    text_width: usize,
    prefix: Option<&str>,
) -> Vec<String>
where
    I: IntoIterator<Item = &'a str>,
{
    let indent_text = " ".repeat(indent);
    let mut lines = Vec::new();
    let mut line: Vec<&'a str> = Vec::new();
    let mut line_len = match prefix {
        Some(prefix) => prefix.chars().count() - 1,
        None => indent - 1,
    };
    for part in parts {
        let part_len = display_width(part);
        if line_len + 1 + part_len > text_width && !line.is_empty() {
            lines.push(format!("{indent_text}{}", line.join(" ")));
            line.clear();
            line_len = indent - 1;
        }
        line.push(part);
        line_len += 1 + part_len;
    }
    if !line.is_empty() {
        lines.push(format!("{indent_text}{}", line.join(" ")));
    }
    if prefix.is_some() {
        if let Some(first) = lines.first_mut() {
            *first = first.chars().skip(indent).collect();
        }
    }
    lines
}

/// CPython's `_get_actions_usage_parts`: mutex groups keep their alternatives
/// as separate wrappable parts, positionals keep declaration order, and a
/// mutex group reached through a positional is emitted in the positional
/// stretch (gh-75949).
fn usage_parts(view: &View, palette: &Palette) -> (Vec<String>, Vec<String>) {
    let len = view.options.len();
    let visible = |index: usize| view.options[index].help != SUPPRESS;
    let mut group_of: Vec<Option<usize>> = vec![None; len];
    for (group_index, group) in view.groups.iter().enumerate() {
        if !group.mutex {
            continue;
        }
        for &member in &group.members {
            if member < len {
                group_of[member] = Some(group_index);
            }
        }
    }
    let push_group = |parts: &mut Vec<String>, required: bool, members: &[usize]| {
        let start = parts.len();
        let in_group = members.len() > 1;
        for &member in members {
            parts.push(summary_usage_part(
                view,
                &view.options[member],
                palette,
                in_group,
                required,
            ));
        }
        if in_group && !parts[start..].is_empty() {
            let opening = if required { "(" } else { "[" };
            parts[start] = format!("{opening}{}", parts[start]);
            let last = parts.len() - 1;
            for part in &mut parts[start..last] {
                part.push_str(" |");
            }
            parts[last].push(if required { ')' } else { ']' });
        }
    };

    let mut consumed = vec![false; len];
    let mut positional_groups: Vec<(bool, Vec<usize>)> = Vec::new();
    for (index, spec) in view.options.iter().enumerate() {
        if !spec.positional || !visible(index) {
            continue;
        }
        match group_of[index] {
            Some(group_index) => {
                let group = &view.groups[group_index];
                let mut members: Vec<usize> = group
                    .members
                    .iter()
                    .copied()
                    .filter(|&member| {
                        member < len
                            && !view.options[member].positional
                            && visible(member)
                            && !consumed[member]
                            && group_of[member] == Some(group_index)
                    })
                    .collect();
                members.push(index);
                for &member in &members {
                    consumed[member] = true;
                }
                positional_groups.push((group.required, members));
            }
            None => {
                consumed[index] = true;
                positional_groups.push((false, vec![index]));
            }
        }
    }

    let mut optional_groups: Vec<(bool, Vec<usize>)> = Vec::new();
    for (index, spec) in view.options.iter().enumerate() {
        if spec.positional || !visible(index) || consumed[index] {
            continue;
        }
        match group_of[index] {
            Some(group_index) => {
                let group = &view.groups[group_index];
                let mut members = vec![index];
                for &member in &group.members {
                    if member != index
                        && member < len
                        && !view.options[member].positional
                        && visible(member)
                        && !consumed[member]
                        && group_of[member] == Some(group_index)
                    {
                        members.push(member);
                    }
                }
                for &member in &members {
                    consumed[member] = true;
                }
                optional_groups.push((group.required, members));
            }
            None => {
                consumed[index] = true;
                optional_groups.push((false, vec![index]));
            }
        }
    }

    let mut optionals = Vec::new();
    for (required, members) in &optional_groups {
        push_group(&mut optionals, *required, members);
    }
    let mut positionals = Vec::new();
    for (required, members) in &positional_groups {
        push_group(&mut positionals, *required, members);
    }
    if let Some(subparsers) = &view.subparsers {
        if subparsers.help != SUPPRESS {
            positionals.push(
                palette.paint(&palette.summary_action, &subparser_metavar(subparsers)),
            );
        }
    }
    (optionals, positionals)
}

/// The positional-only usage of `view` (used as `add_subparsers`' `prog`).
fn positionals_usage_line(view: &View, width: usize) -> String {
    let palette = Palette::plain();
    let (_, positionals) = usage_parts(view, &palette);
    let mut parts = vec![view.prog.clone()];
    parts.extend(positionals.iter().cloned());
    let joined = parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if display_width(&joined) <= width {
        return joined;
    }
    let prog_width = view.prog.chars().count();
    let indent = prog_width + 1;
    let lines = wrap_usage_parts(
        std::iter::once(view.prog.as_str()).chain(
            positionals
                .iter()
                .map(String::as_str)
                .filter(|part| !part.is_empty()),
        ),
        indent,
        width,
        None,
    );
    // CPython strips the leading indent from the first line (it passed an
    // empty prefix); `add_parser` then prefixes the command name.
    lines
        .first()
        .map(|line| line[indent.min(line.len())..].to_string())
        .into_iter()
        .chain(lines.into_iter().skip(1))
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_usage_text_with(view: &View, palette: &Palette, width: usize) -> String {
    if let Some(usage) = &view.usage {
        let colored_prog = format!(
            "{}{}{}{}",
            palette.prog, view.prog, palette.reset, palette.prog_extra
        );
        let usage = usage.replace("%(prog)s", &colored_prog);
        return format!(
            "{}usage: {}{}{}{}\n",
            palette.usage, palette.reset, palette.prog_extra, usage, palette.reset
        );
    }
    let (optionals, positionals) = usage_parts(view, palette);

    // CPython lays the usage out as `prog` followed by the optionals and then
    // the positionals, wrapping at `text_width` columns when it does not fit.
    const PREFIX: &str = "usage: ";
    let prefix_width = PREFIX.chars().count();
    let prog_width = view.prog.chars().count();
    // CPython joins with `filter(None, ...)`, so an empty prog or an empty
    // action spelling contributes no separator.
    let mut joined = String::new();
    for part in std::iter::once(view.prog.as_str())
        .chain(optionals.iter().map(String::as_str))
        .chain(positionals.iter().map(String::as_str))
    {
        if part.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            joined.push(' ');
        }
        joined.push_str(part);
    }
    let mut rendered = joined;
    if prefix_width + display_width(&rendered) > width {
        let short_prog = (prefix_width + prog_width) as u128 * 4 <= width as u128 * 3;
        if short_prog {
            // Follow the program name with the optionals, aligning the
            // continuation lines under the first action.
            let indent = prefix_width + prog_width + 1;
            let lines = if !optionals.is_empty() {
                let mut lines = wrap_usage_parts(
                    std::iter::once(view.prog.as_str()).chain(optionals.iter().map(String::as_str)),
                    indent,
                    width,
                    Some(PREFIX),
                );
                lines.extend(wrap_usage_parts(
                    positionals.iter().map(String::as_str),
                    indent,
                    width,
                    None,
                ));
                lines
            } else if !positionals.is_empty() {
                wrap_usage_parts(
                    std::iter::once(view.prog.as_str())
                        .chain(positionals.iter().map(String::as_str)),
                    indent,
                    width,
                    Some(PREFIX),
                )
            } else {
                vec![view.prog.clone()]
            };
            rendered = lines.join("\n");
        } else {
            // The program name alone nearly fills the line: put it on its own
            // line and indent every action by the usage prefix width.
            let indent = prefix_width;
            let mut lines = wrap_usage_parts(
                optionals
                    .iter()
                    .chain(positionals.iter())
                    .map(String::as_str),
                indent,
                width,
                None,
            );
            if lines.len() > 1 {
                // Optionals and positionals each start a fresh block.
                lines = wrap_usage_parts(optionals.iter().map(String::as_str), indent, width, None);
                lines.extend(wrap_usage_parts(
                    positionals.iter().map(String::as_str),
                    indent,
                    width,
                    None,
                ));
            }
            lines.insert(0, view.prog.clone());
            rendered = lines.join("\n");
        }
    }

    // Color only the program name; the action parts already carry their own
    // styles.
    let rest = rendered
        .strip_prefix(view.prog.as_str())
        .unwrap_or(rendered.as_str());
    let mut text = format!(
        "{}usage: {}{}{}{}{}",
        palette.usage, palette.reset, palette.prog, view.prog, palette.reset, rest
    );
    text.push('\n');
    text
}

/// The subparsers action's usage spelling (`_format_args` for `PARSER`).
fn subparser_metavar(subparsers: &SubparsersState) -> String {
    let label = subparsers
        .metavar
        .clone()
        .unwrap_or_else(|| subparsers.choices_metavar());
    format!("{label} ...")
}

/// The subparsers action's help-listing invocation: `_metavar_formatter` with
/// a count of one, so no `...` suffix.
fn subparser_invocation(subparsers: &SubparsersState) -> String {
    subparsers
        .metavar
        .clone()
        .unwrap_or_else(|| subparsers.choices_metavar())
}

/// One `_ChoicesPseudoAction` invocation: `name (alias1, alias2)`.
fn subparser_choice_invocation(entry: &SubparserEntry) -> String {
    if entry.aliases.is_empty() {
        entry.name.clone()
    } else {
        format!("{} ({})", entry.name, entry.aliases.join(", "))
    }
}

fn help_invocation(view: &View, spec: &ArgSpec) -> String {
    if spec.positional {
        return positional_metavar(view, spec);
    }
    if spec.action == ActionKind::BooleanOptional {
        // `flags` holds the interleaved positive/negative spellings.
        return spec.flags.join(", ");
    }
    if spec.action.takes_no_value() {
        return spec.flags.join(", ");
    }
    let metavar = metavar_for(view, spec);
    let suffix = value_usage(spec, &metavar);
    let options = spec.flags.join(", ");
    if suffix.is_empty() {
        options
    } else {
        format!("{options} {suffix}")
    }
}

/// ANSI style for an option spelling in the help listing: CPython uses the
/// bold variants there and the summary variants in usage lines.
fn help_option_style<'a>(palette: &'a Palette, flag: &str) -> &'a str {
    if flag.chars().count() > 2 {
        &palette.long_option
    } else {
        &palette.short_option
    }
}

fn help_invocation_colored(view: &View, spec: &ArgSpec, palette: &Palette) -> String {
    if spec.positional {
        return palette.paint(&palette.action, &positional_metavar(view, spec));
    }
    let paint_flag = |flag: &String| palette.paint(help_option_style(palette, flag), flag);
    if spec.action == ActionKind::BooleanOptional {
        return spec
            .flags
            .iter()
            .map(paint_flag)
            .collect::<Vec<_>>()
            .join(", ");
    }
    if spec.action.takes_no_value() {
        return spec
            .flags
            .iter()
            .map(paint_flag)
            .collect::<Vec<_>>()
            .join(", ");
    }
    let metavar = metavar_for(view, spec);
    let suffix = value_usage(spec, &metavar);
    let options = spec
        .flags
        .iter()
        .map(paint_flag)
        .collect::<Vec<_>>()
        .join(", ");
    if suffix.is_empty() {
        options
    } else {
        format!("{options} {}{suffix}{}", palette.label, palette.reset)
    }
}

/// Returns `(rendered help, whether the action has any help at all)`.
///
/// CPython decides between "same line" and "next line" from the raw
/// `action.help` truthiness, but renders the `ArgumentDefaultsHelpFormatter`
/// suffix and `%(name)s` expansions afterwards.
fn help_text_for(view: &View, spec: &ArgSpec) -> (String, bool) {
    if spec.help == SUPPRESS {
        return (String::new(), false);
    }
    let has_help = !spec.help.is_empty();
    let mut text = spec.help.clone();
    if view.allocator_formatter()
        && !text.contains("%(default)")
        && !spec.required
        && (!spec.positional
            || matches!(spec.nargs, Nargs::Optional | Nargs::ZeroOrMore))
    {
        if let Some(default) = effective_default(view, spec) {
            text.push_str(&format!(" (default: {})", value::to_string(default)));
        }
    }
    if text.contains('%') {
        text = expand_help(view, spec, &text);
    }
    (text, has_help)
}

/// Expands the `%(name)s` placeholders argparse accepts in help strings.
fn expand_help(view: &View, spec: &ArgSpec, text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find('%') {
        out.push_str(&rest[..index]);
        rest = &rest[index..];
        if let Some(tail) = rest.strip_prefix("%%") {
            out.push('%');
            rest = tail;
            continue;
        }
        let Some(open) = rest.strip_prefix("%(") else {
            out.push('%');
            rest = &rest[1..];
            continue;
        };
        let Some(close) = open.find(')') else {
            out.push_str(rest);
            return out;
        };
        let key = &open[..close];
        let after = &open[close + 1..];
        let Some(conversion) = after.strip_prefix('s') else {
            out.push_str(rest);
            return out;
        };
        let value = match key {
            "prog" => view.prog.clone(),
            "default" => match effective_default(view, spec) {
                Some(default) => value::to_string(default),
                None => String::new(),
            },
            "type" => {
                if spec.type_fn == NONE {
                    "None".to_string()
                } else if let Some(function) = value::as_function(spec.type_fn) {
                    function.name.clone()
                } else if let Some(name) = value::class_display_name(spec.type_fn) {
                    name.to_string()
                } else {
                    value::to_string(spec.type_fn)
                }
            }
            "choices" => spec
                .choices
                .as_ref()
                .map(|choices| {
                    choices
                        .iter()
                        .map(|choice| str_choice(*choice))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default(),
            "const" => value::to_string(spec.const_value),
            "dest" => spec.dest.clone(),
            "metavar" => spec
                .metavar
                .clone()
                .unwrap_or_else(|| positional_metavar(view, spec)),
            _ => {
                out.push_str(rest);
                return out;
            }
        };
        out.push_str(&value);
        rest = conversion;
    }
    out.push_str(rest);
    out
}

fn effective_default(view: &View, spec: &ArgSpec) -> Option<i64> {
    if let Some((_, default)) = view
        .defaults
        .iter()
        .find(|(name, _)| name.as_str() == spec.dest)
    {
        return Some(*default);
    }
    if value::as_str(spec.default) == Some(SUPPRESS) {
        return None;
    }
    Some(spec.default)
}

struct HelpEntry {
    invoked: String,
    invoked_colored: String,
    help: String,
    /// CPython renders the help column based on the raw `action.help`
    /// truthiness, even when the expanded text is empty.
    has_help: bool,
    indent: usize,
}

impl HelpEntry {
    fn new(view: &View, spec: &ArgSpec, palette: &Palette, indent: usize) -> HelpEntry {
        let (help, has_help) = help_text_for(view, spec);
        HelpEntry {
            invoked: help_invocation(view, spec),
            invoked_colored: help_invocation_colored(view, spec, palette),
            help,
            has_help,
            indent,
        }
    }
}

/// Subparser action and `_ChoicesPseudoAction` entries.
fn subparser_help_entries(
    view: &View,
    subparsers: &SubparsersState,
    palette: &Palette,
    indent: usize,
) -> Vec<HelpEntry> {
    let mut entries = Vec::new();
    let help_visible = !subparsers.help.is_empty() && subparsers.help != SUPPRESS;
    entries.push(HelpEntry {
        invoked: subparser_invocation(subparsers),
        invoked_colored: palette
            .paint(&palette.action, &subparser_invocation(subparsers)),
        help: subparsers.help.replace("%(prog)s", &view.prog),
        has_help: help_visible,
        indent,
    });
    for entry in &subparsers.parsers {
        // CPython lists only choices that declare a help text.
        if entry.help.is_empty() || entry.help == SUPPRESS {
            continue;
        }
        let invocation = subparser_choice_invocation(entry);
        entries.push(HelpEntry {
            invoked: invocation.clone(),
            invoked_colored: palette.paint(&palette.action, &invocation),
            help: entry.help.replace("%(prog)s", &view.prog),
            has_help: true,
            indent: indent.saturating_mul(2),
        });
    }
    entries
}

/// Layout parameters CPython's `HelpFormatter` reads from its instance.
#[derive(Clone, Copy)]
struct FormatterLayout {
    indent_increment: usize,
    max_help_position: usize,
    width: usize,
}

impl Default for FormatterLayout {
    fn default() -> Self {
        Self {
            indent_increment: 2,
            max_help_position: 24,
            width: default_formatter_width(),
        }
    }
}

/// Instantiates `formatter_class(prog)` and copies its layout parameters.
///
/// `view.formatter_class` is replaced with the instance's class, so behaviour
/// (`RawTextHelpFormatter`, `ArgumentDefaultsHelpFormatter`, ...) follows
/// subclasses and callables that return a formatter, exactly as CPython reads
/// the overridden methods from the constructed formatter.
fn resolve_formatter_layout(view: &mut View) -> FormatterLayout {
    let mut layout = FormatterLayout::default();
    if view.formatter_class == NONE {
        return layout;
    }
    let prog = text_value(&view.prog);
    let roots = crate::heap::root_values(std::slice::from_ref(&prog));
    let instance = crate::core::builtins::call(view.formatter_class, 1, [prog].as_ptr());
    let instance_roots = crate::heap::root_values(std::slice::from_ref(&instance));
    crate::heap::release_roots(roots);
    if exc::pending() {
        crate::heap::release_roots(instance_roots);
        return layout;
    }
    if let Some(state) = value::as_instance(instance) {
        view.formatter_class = state.class;
    }
    layout.indent_increment =
        formatter_layout_attr(instance, "_indent_increment", layout.indent_increment);
    if !exc::pending() {
        layout.max_help_position =
            formatter_layout_attr(instance, "_max_help_position", layout.max_help_position);
    }
    if !exc::pending() {
        layout.width = formatter_layout_attr(instance, "_width", layout.width);
    }
    crate::heap::release_roots(instance_roots);
    layout
}

/// Reads a non-negative integer layout attribute, falling back to `default`
/// when the formatter does not define it.
fn formatter_layout_attr(instance: i64, name: &str, default: usize) -> usize {
    let attribute = crate::core::methods::getattr(instance, name.as_ptr(), name.len());
    if exc::pending() {
        if exc::pending_tag() == i64::from(ATTRIBUTE_ERROR) {
            exc::clear();
        }
        return default;
    }
    match value::as_integer(attribute) {
        Some(number) => number.max(0) as usize,
        None => default,
    }
}

fn format_help_text(view: &View) -> String {
    let mut resolved = view.clone();
    let layout = resolve_formatter_layout(&mut resolved);
    if exc::pending() {
        return String::new();
    }
    let view = &resolved;
    let palette = active_palette(view.color);
    let indent = layout.indent_increment;
    // `(title, description, entries)` in CPython's `_action_groups` order.
    let mut sections: Vec<(String, Option<String>, Vec<HelpEntry>)> = Vec::new();

    // Positional arguments (including an untitled subparsers action).
    let mut positional_entries = Vec::new();
    for spec in view.options.iter().filter(|spec| spec.positional) {
        if spec.help == SUPPRESS {
            continue;
        }
        positional_entries.push(HelpEntry::new(view, spec, &palette, indent));
    }
    if let Some(subparsers) = &view.subparsers {
        if subparsers.title.is_none() {
            positional_entries.extend(subparser_help_entries(view, subparsers, &palette, indent));
        }
    }
    if !positional_entries.is_empty() {
        sections.push(("positional arguments".to_string(), None, positional_entries));
    }

    // Options by display group.
    // The default group first.
    let mut default_entries = Vec::new();
    for spec in view.options.iter().filter(|spec| !spec.positional) {
        if view.display_group(spec) != 0 {
            continue;
        }
        if spec.help == SUPPRESS {
            continue;
        }
        default_entries.push(HelpEntry::new(view, spec, &palette, indent));
    }
    if !default_entries.is_empty() {
        sections.push(("options".to_string(), None, default_entries));
    }
    for (index, group) in view.groups.iter().enumerate() {
        if index == 0 || group.mutex {
            continue;
        }
        let mut entries = Vec::new();
        for spec in view.options.iter() {
            if spec.positional || view.display_group(spec) != index {
                continue;
            }
            if spec.help == SUPPRESS {
                continue;
            }
            entries.push(HelpEntry::new(view, spec, &palette, indent));
        }
        if !entries.is_empty() {
            let title = group.title.clone().unwrap_or_else(|| "options".to_string());
            sections.push((title, group.description.clone(), entries));
        }
    }
    // A titled subparsers action forms its own display group after the
    // declared groups (CPython creates it when `add_subparsers` runs).
    if let Some(subparsers) = &view.subparsers {
        if let Some(title) = &subparsers.title {
            let entries = subparser_help_entries(view, subparsers, &palette, indent);
            sections.push((
                title.clone(),
                subparsers.description.clone(),
                entries,
            ));
        }
    }

    let max_invocation = sections
        .iter()
        .flat_map(|(_, _, entries)| entries.iter())
        .map(|entry| entry.indent + entry.invoked.chars().count())
        .max()
        .unwrap_or(0);
    let help_position = (max_invocation + 2).min(layout.max_help_position);

    let mut text = format_usage_text_with(view, &palette, layout.width);
    if let Some(description) = &view.description {
        let description = description.replace("%(prog)s", &view.prog);
        text.push('\n');
        if view.raw_text() || view.raw_description() {
            text.push_str(&description);
        } else {
            text.push_str(&wrap_text(&description, layout.width.max(11), 0));
        }
        text.push('\n');
    }
    for (title, description, entries) in sections {
        text.push('\n');
        text.push_str(&palette.heading);
        text.push_str(&title);
        text.push(':');
        text.push_str(&palette.reset);
        text.push('\n');
        if let Some(description) = &description {
            if view.raw_text() || view.raw_description() {
                text.push_str(description);
            } else {
                let width = layout.width.saturating_sub(indent).max(11);
                for line in wrap_text(description, width, indent).split('\n') {
                    text.push_str(line);
                    text.push('\n');
                }
            }
            text.push('\n');
        }
        for entry in entries {
            let header = format!("{}{}", " ".repeat(entry.indent), entry.invoked);
            let colored_header = format!("{}{}", " ".repeat(entry.indent), entry.invoked_colored);
            if !entry.has_help {
                text.push_str(&colored_header);
                text.push('\n');
                continue;
            }
            if header.chars().count() + 2 <= help_position {
                text.push_str(&colored_header);
                let padding = help_position.saturating_sub(header.chars().count());
                text.push_str(&" ".repeat(padding.max(2)));
            } else {
                text.push_str(&colored_header);
                text.push('\n');
                text.push_str(&" ".repeat(help_position));
            }
            let width = layout.width.saturating_sub(help_position).max(11);
            let wrapped = if view.raw_text() {
                // `RawTextHelpFormatter._split_lines` returns the lines as
                // written instead of re-filling them.
                entry.help.lines().collect::<Vec<_>>().join("\n")
            } else {
                wrap_text(&entry.help, width, 0)
            };
            for (line_index, line) in wrapped.split('\n').enumerate() {
                if line_index > 0 {
                    text.push('\n');
                    text.push_str(&" ".repeat(help_position));
                }
                text.push_str(line);
            }
            text.push('\n');
        }
    }
    if let Some(epilog) = &view.epilog {
        let epilog = epilog.replace("%(prog)s", &view.prog);
        text.push('\n');
        if view.raw_text() || view.raw_description() {
            text.push_str(&epilog);
        } else {
            text.push_str(&wrap_text(&epilog, layout.width.max(11), 0));
        }
        text.push('\n');
    }
    text
}

/// `textwrap.fill` as CPython's `HelpFormatter` uses it: ASCII whitespace
/// runs collapse to one space (so `\u{a0}` is *not* a break), the text is
/// filled to `width` columns and every line starts with `indent` spaces.
fn wrap_text(text: &str, width: usize, indent: usize) -> String {
    let mut collapsed = String::with_capacity(text.len());
    let mut last_space = true;
    for ch in text.chars() {
        if matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c') {
            if !last_space {
                collapsed.push(' ');
                last_space = true;
            }
        } else {
            collapsed.push(ch);
            last_space = false;
        }
    }
    let trimmed = collapsed.trim_matches(' ');
    if trimmed.is_empty() {
        return String::new();
    }
    let content_width = width.saturating_sub(indent).max(1);
    let padding = " ".repeat(indent);
    let mut lines: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in trimmed.split(' ') {
        let word_len = word.chars().count();
        if !line.is_empty() && line.chars().count() + 1 + word_len <= content_width {
            line.push(' ');
            line.push_str(word);
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        if word_len <= content_width {
            line.push_str(word);
            continue;
        }
        // `textwrap` breaks words longer than the line.
        let mut chunk = String::new();
        for ch in word.chars() {
            if chunk.chars().count() == content_width {
                lines.push(std::mem::take(&mut chunk));
            }
            chunk.push(ch);
        }
        line = chunk;
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
        .into_iter()
        .map(|line| format!("{padding}{line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

// -------------------------------------------------------------------------
// Attribute access
// -------------------------------------------------------------------------

/// Data attributes of an `ArgumentParser`.
pub(crate) fn parser_attr(obj: i64, attr: &str) -> Option<i64> {
    let state = parser_ref(obj)?;
    match attr {
        "prog" => Some(match &state.prog {
            Some(prog) => text_value(prog),
            None => text_value(&default_prog()),
        }),
        "usage" => Some(match &state.usage {
            Some(usage) => text_value(usage),
            None => NONE,
        }),
        "description" => Some(match &state.description {
            Some(description) => text_value(description),
            None => NONE,
        }),
        "epilog" => Some(match &state.epilog {
            Some(epilog) => text_value(epilog),
            None => NONE,
        }),
        "formatter_class" => Some(state.formatter_class),
        "prefix_chars" => Some(text_value(&state.prefix_chars)),
        "fromfile_prefix_chars" => Some(match &state.fromfile_prefix_chars {
            Some(chars) => text_value(chars),
            None => NONE,
        }),
        "argument_default" => Some(state.argument_default),
        "conflict_handler" => Some(text_value(&state.conflict_handler)),
        "add_help" => Some(if state.add_help {
            value::TRUE
        } else {
            value::FALSE
        }),
        "allow_abbrev" => Some(if state.allow_abbrev {
            value::TRUE
        } else {
            value::FALSE
        }),
        "exit_on_error" => Some(if state.exit_on_error {
            value::TRUE
        } else {
            value::FALSE
        }),
        "suggest_on_error" => Some(if state.suggest_on_error {
            value::TRUE
        } else {
            value::FALSE
        }),
        "color" => Some(if state.color {
            value::TRUE
        } else {
            value::FALSE
        }),
        _ => None,
    }
}

/// Extra names `vars(argparse)` lists beyond the central spec.
///
/// `ONE_OR_MORE`, `OPTIONAL` and `ZERO_OR_MORE` are documented `nargs`
/// sentinels exported by `argparse.__all__` but absent from the spec's
/// constant table, so without this hook `vars(argparse)` and `__all__`
/// disagree (`test_argparse.TestImportStar`).
fn names() -> &'static [&'static str] {
    &["ONE_OR_MORE", "OPTIONAL", "ZERO_OR_MORE"]
}

/// Entry points consumed by the shared dispatcher through the generated
/// registry (`crate::modules::registry`).
pub(crate) static DEF: ModuleDef = ModuleDef {
    call: Some(call),
    call_kw: Some(call_kw),
    constant: Some(constant_marker),
    getattr: Some(attribute),
    names: Some(names),
    ..ModuleDef::EMPTY
};

/// Materialises the legacy `constant_value` marker list: help formatters,
/// action/error classes, `__all__`, `_sys` and the `SUPPRESS`/`REMAINDER`
/// sentinels. Returning `None` lets the shared dispatcher fall through.
fn constant_marker(name: &str) -> Option<i64> {
    match name {
        "RawTextHelpFormatter"
        | "RawDescriptionHelpFormatter"
        | "ArgumentDefaultsHelpFormatter"
        | "MetavarTypeHelpFormatter"
        | "HelpFormatter"
        | "Action"
        | "BooleanOptionalAction"
        | "ArgumentError"
        | "ArgumentTypeError"
        | "__all__"
        | "_sys"
        | "SUPPRESS"
        | "REMAINDER"
        | "PARSER"
        | "ONE_OR_MORE"
        | "OPTIONAL"
        | "ZERO_OR_MORE"
        | "FileType" => Some(constant(name)),
        _ => None,
    }
}

/// Reproduces the central `module_get_default_named` block: the native
/// `ArgumentParser`/`Namespace` classes, the pinned `argparse.py` source path,
/// and the class-method function values (`ArgumentParser.add_argument`,
/// `Action.__call__`, ...).
fn attribute(name: &str) -> Option<i64> {
    // Constants the central spec may not list (the nargs sentinels, `__all__`,
    // the formatter/action classes) resolve through the module's own table so
    // `from argparse import ONE_OR_MORE` and `hasattr` work.
    if let Some(value) = constant_marker(name) {
        return Some(value);
    }
    if matches!(name, "ArgumentParser" | "Namespace" | "FileType") {
        return Some(constant(name));
    }
    if name == "__file__" {
        // The implementation is native, but the compatibility oracle is the
        // vendored 3.14.9 `argparse.py`; introspection and translation tests
        // read that source.
        let path = crate::modules::bundled_stdlib_root()?.join("argparse.py");
        if path.is_file() {
            return Some(value::str_alloc(path.to_string_lossy().into_owned()));
        }
        return None;
    }
    let (class_name, method) = name.split_once('.')?;
    if !matches!(class_name, "ArgumentParser" | "Action" | "ArgumentError") {
        return None;
    }
    let class = constant(class_name);
    value::class_member(class, method).map(|(_, function)| function)
}

#[cfg(test)]
mod tests;
