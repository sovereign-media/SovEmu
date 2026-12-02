//! Controllers as docs/CONTROLLERS.md describes them, shared by every client: the inputs a
//! controller or a keyboard can bind, the RetroPad buttons they drive, how a mapping is written
//! (in the API and in the environment's `SovEmu__Controllers__<n>__Bindings`) and the checks a
//! mapping must pass; and what each system calls its buttons, with diagrams ([`controls`]).
//! Storing mappings is the server's (`sovemu-play`); this crate holds no state.

pub mod controls;

use serde::{Deserialize, Serialize};

/// The inputs a controller (anything but the keyboard) can bind, named by position.
pub const PAD_INPUTS: [&str; 16] = [
    "south", "east", "west", "north", "l1", "r1", "l2", "r2", "select", "start", "l3", "r3", "up",
    "down", "left", "right",
];
/// A controller's stick directions (a stick pushed past half-way), bindable like buttons.
pub const STICK_INPUTS: [&str; 8] =
    ["ls_up", "ls_down", "ls_left", "ls_right", "rs_up", "rs_down", "rs_left", "rs_right"];
/// The keyboard's fast-forward and rewind keys, which cannot be bound.
const RESERVED_KEYS: [&str; 2] = ["Tab", "Backspace"];
const MAX_ID: usize = 64;
const MAX_NAME: usize = 128;
const MAX_KEY: usize = 32;
const MAX_BINDINGS: usize = 64;

/// A RetroPad button (libretro's RETRO_DEVICE_ID_JOYPAD_*).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "graphql", derive(async_graphql::Enum))]
#[serde(rename_all = "UPPERCASE")]
#[cfg_attr(feature = "graphql", graphql(rename_items = "UPPERCASE"))]
pub enum PadButton {
    B,
    Y,
    Select,
    Start,
    Up,
    Down,
    Left,
    Right,
    A,
    X,
    L,
    R,
    L2,
    R2,
    L3,
    R3,
}

/// One input driving one button.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "graphql", derive(async_graphql::SimpleObject, async_graphql::InputObject))]
#[cfg_attr(feature = "graphql", graphql(input_name = "BindingInput"))]
pub struct Binding {
    /// A controller input (`south`, `l1`, `up` …) or a keyboard's `KeyboardEvent.code`.
    pub input: String,
    pub button: PadButton,
}

/// A default mapping declared in the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerSpec {
    pub controller: String,
    /// A system id, or empty for every system.
    pub system: String,
    pub name: String,
    pub bindings: Vec<Binding>,
}

/// Checks an optional system id and gives the tables' form of it.
pub fn system_key(system: Option<&str>) -> Result<String, String> {
    match system.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(String::new()),
        Some(id) => sovemu_library::systems::by_id(id)
            .map(|s| s.id.to_owned())
            .ok_or_else(|| format!("{id:?} is not a system")),
    }
}

/// A button by its libretro name (`B`, `SELECT`, `L2` …), as the API and the environment write it.
pub fn parse_button(name: &str) -> Option<PadButton> {
    serde_json::from_value(serde_json::Value::String(name.trim().to_ascii_uppercase())).ok()
}

/// `south:B,east:A`, the environment's form of a binding list.
pub fn bindings_line(bindings: &[Binding]) -> String {
    let pairs: Vec<String> = bindings
        .iter()
        .map(|b| {
            let button = serde_json::to_value(b.button).ok();
            format!("{}:{}", b.input, button.as_ref().and_then(|v| v.as_str()).unwrap_or(""))
        })
        .collect();
    pairs.join(",")
}

/// Parses `south:B, east:A` (the environment's `__BINDINGS`).
pub fn parse_bindings(line: &str) -> Result<Vec<Binding>, String> {
    line.split(',')
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (input, button) =
                pair.split_once(':').ok_or_else(|| format!("{pair:?} is not input:BUTTON"))?;
            let button = parse_button(button).ok_or_else(|| {
                format!("{button:?} is not a RetroPad button (B, A, SELECT, L2 …)")
            })?;
            Ok(Binding { input: input.trim().to_owned(), button })
        })
        .collect()
}

/// Whether `id` is a controller ID's shape: lowercase ASCII letters, digits, `-` and `:`.
fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_ID
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b':')
}

/// Checks a mapping against docs/CONTROLLERS.md: known input names for a controller, plain
/// `KeyboardEvent.code` values (not the hotkeys) for the keyboard, each input at most once.
pub fn check(controller: &str, name: &str, bindings: &[Binding]) -> Result<(), String> {
    if !valid_id(controller) {
        return Err("a controller ID is up to 64 lowercase letters, digits, '-' and ':'".into());
    }
    if name.chars().count() > MAX_NAME {
        return Err("a controller name is up to 128 characters".into());
    }
    if bindings.len() > MAX_BINDINGS {
        return Err("a mapping has up to 64 bindings".into());
    }
    let keyboard = controller == "keyboard";
    let mut seen = std::collections::HashSet::new();
    for b in bindings {
        let ok = if keyboard {
            !b.input.is_empty()
                && b.input.len() <= MAX_KEY
                && b.input.bytes().all(|c| c.is_ascii_alphanumeric())
                && !RESERVED_KEYS.contains(&b.input.as_str())
        } else {
            PAD_INPUTS.contains(&b.input.as_str()) || STICK_INPUTS.contains(&b.input.as_str())
        };
        if !ok {
            return Err(format!(
                "'{}' is not an input a {} can bind",
                b.input,
                if keyboard { "keyboard" } else { "controller" }
            ));
        }
        if !seen.insert(b.input.as_str()) {
            return Err(format!("'{}' is bound twice", b.input));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(input: &str, button: PadButton) -> Binding {
        Binding { input: input.to_owned(), button }
    }

    #[test]
    fn checks_ids_and_inputs() {
        assert!(check("xbox", "Xbox Wireless Controller", &[b("south", PadButton::A)]).is_ok());
        assert!(check("xbox", "", &[b("ls_left", PadButton::L), b("rs_up", PadButton::X)]).is_ok());
        assert!(check("xbox", "", &[b("ls_diagonal", PadButton::L)]).is_err());
        assert!(check("pad:2dc8:6101", "", &[b("start", PadButton::Start)]).is_ok());
        assert!(
            check("keyboard", "", &[b("KeyZ", PadButton::B), b("ArrowUp", PadButton::Up)]).is_ok()
        );
        assert!(check("Xbox", "", &[]).is_err(), "IDs are lowercase");
        assert!(check("", "", &[]).is_err());
        assert!(check("xbox", "", &[b("KeyZ", PadButton::B)]).is_err(), "a key on a pad");
        assert!(
            check("keyboard", "", &[b("south", PadButton::B)]).is_ok(),
            "a plain word is a key"
        );
        assert!(check("keyboard", "", &[b("Tab", PadButton::B)]).is_err(), "the hotkeys");
        assert!(check("keyboard", "", &[b("Key Z", PadButton::B)]).is_err());
        assert!(check("xbox", "", &[b("south", PadButton::A), b("south", PadButton::B)]).is_err());
    }

    #[test]
    fn reads_and_writes_the_environment_form() {
        let parsed = parse_bindings(" south:a, east:B ,,l2:L2").unwrap();
        assert_eq!(
            parsed,
            vec![b("south", PadButton::A), b("east", PadButton::B), b("l2", PadButton::L2)]
        );
        assert_eq!(bindings_line(&parsed), "south:A,east:B,l2:L2");
        assert!(parse_bindings("south").is_err());
        assert!(parse_bindings("south:Z").is_err());
        assert_eq!(parse_bindings("").unwrap(), vec![]);
    }

    #[test]
    fn buttons_use_libretro_names() {
        let json = serde_json::to_string(&b("l2", PadButton::L2)).unwrap();
        assert_eq!(json, r#"{"input":"l2","button":"L2"}"#);
        let back: Binding =
            serde_json::from_str(r#"{"input":"select","button":"SELECT"}"#).unwrap();
        assert_eq!(back.button, PadButton::Select);
    }
}
