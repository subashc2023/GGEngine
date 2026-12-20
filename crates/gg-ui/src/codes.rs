gg_diag::codes! {
    /// A UI file's or theme's text can't be read, saying what was expected.
    UI_SYNTAX = "ui.syntax";
    /// A UI file is in the old form, RON.
    UI_OLD_FORMAT = "ui.old_format";
    /// What can't be a name, or a button or a widget without one.
    UI_BAD_NAME = "ui.bad_name";
    /// A name, a property or a block given twice, or two nodes of one name as a UI runs.
    UI_DUPLICATE_NAME = "ui.duplicate_name";
    /// Two items of a list with one key.
    UI_DUPLICATE_KEY = "ui.duplicate_key";
    /// A node of no kind.
    UI_NO_KIND = "ui.no_kind";
    /// A property, a state or a part that isn't there, or that a node's kind lacks.
    UI_BAD_PROPERTY = "ui.bad_property";
    /// A value of the wrong form or out of range.
    UI_BAD_VALUE = "ui.bad_value";
    /// A `$name` that no theme gives, or a theme's token that nothing reads, like a default's.
    UI_NO_TOKEN = "ui.no_token";
    /// A style that isn't in scope.
    UI_NO_STYLE = "ui.no_style";
    /// A component that isn't in scope.
    UI_NO_COMPONENT = "ui.no_component";
    /// A `use` of a file that can't be read.
    UI_NO_FILE = "ui.no_file";
    /// A name that no node of the UI has, or that names no button or widget, nor what holds one.
    UI_NO_NODE = "ui.no_node";
    /// A parameter that's missing or isn't one, or nodes with no `slot` to go in.
    UI_BAD_PARAM = "ui.bad_param";
    /// A style, a component, a token or a `use` that comes back to itself.
    UI_CYCLE = "ui.cycle";
    /// A name that `data`, a list's items or a component's parameters don't have.
    UI_NO_DATA = "ui.no_data";
    /// Data, or a value code sets, of another type than is needed there.
    UI_WRONG_TYPE = "ui.wrong_type";
    /// Past a file's nodes, or as a UI runs, past its nodes, so later items are dropped.
    UI_TOO_MANY_NODES = "ui.too_many_nodes";
    /// Past another of a UI file's limits.
    UI_TOO_BIG = "ui.too_big";
    /// Code sets a name that the UI's file doesn't declare.
    UI_UNBOUND = "ui.unbound";
    /// Focus or a value asked of a node whose kind takes no focus or holds no value.
    UI_WRONG_KIND = "ui.wrong_kind";
    /// A UI file has focusable controls without prompts showing how to navigate or confirm them.
    UI_NO_PROMPTS = "ui.no_prompts";
}
