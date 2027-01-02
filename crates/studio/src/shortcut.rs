use std::{io::ErrorKind, path::PathBuf, rc::Rc};

use anyhow::Result;
use gpui::{
    Action, App, BorrowAppContext as _, Global, KeyBinding, KeyBindingContextPredicate,
    KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, ModifiersChangedEvent, MouseButton,
    NavigationDirection, OperatingSystem, SharedString, actions,
};
use serde_json::Value;

use crate::{
    clipboard::{CopyPixels, PastePixels},
    documents::{Redo, Undo},
    file::{NewDocument, OpenFile, Quit},
    settings::OpenSettings,
    tools::ToolManager,
};

actions!(
    studio,
    [
        ZoomIn,
        ZoomOut,
        ActualSize,
        BrushTool,
        EraserTool,
        EyedropperTool,
        ZoomTool,
        RotateTool,
        HandTool,
        MoveTool,
        SelectTool,
        FillTool,
        TransformTool,
        LiquifyTool,
        SymmetryTool,
        ToggleSymmetry,
        Deselect,
        ApplyTransform,
        CancelTransform,
        SwapColors,
        ToggleTransparent
    ]
);

pub const CANVAS: &str = "Canvas";

#[derive(Clone, Debug, PartialEq)]
pub struct Shortcut {
    trigger: Trigger,
    target: ShortcutTarget,
    context: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Trigger {
    Keystroke(Keystroke),
    Modifiers(Modifiers),
    PenBarrel,
    PenEraser,
    MouseButton(MouseButton),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ShortcutTarget {
    Command {
        action: SharedString,
        data: Option<Value>,
    },
    Hold(HoldTarget),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldTarget {
    Pan,
    Eyedropper,
    Eraser,
}

#[derive(Clone, Debug)]
pub struct InvalidShortcut {
    context: Option<SharedString>,
    trigger: SharedString,
    reason: SharedString,
}

pub struct ShortcutManager {
    shortcuts: Vec<Shortcut>,
    invalid: Vec<InvalidShortcut>,
    pressed: Vec<(Trigger, HoldTarget)>,
    frozen: bool,
    base: Vec<KeyBinding>,
}

impl Global for ShortcutManager {}

impl ShortcutManager {
    pub fn key_down(context: &str, event: &KeyDownEvent, cx: &mut App) -> bool {
        cx.update_global(|this: &mut Self, cx| {
            let keystroke = &event.keystroke;
            let Some((trigger, target)) = this.hold(context, |trigger| {
                matches!(trigger, Trigger::Keystroke(bound)
                    if bound.key == keystroke.key && bound.modifiers == keystroke.modifiers)
            }) else {
                return false;
            };
            if !event.is_held {
                this.press(trigger, target, cx);
            }
            true
        })
    }

    pub fn key_up(event: &KeyUpEvent, cx: &mut App) -> bool {
        cx.update_global(|this: &mut Self, cx| {
            this.release(
                |trigger| matches!(trigger, Trigger::Keystroke(bound) if bound.key == event.keystroke.key),
                cx,
            )
        })
    }

    pub fn modifiers_changed(context: &str, event: &ModifiersChangedEvent, cx: &mut App) {
        cx.update_global(|this: &mut Self, cx| {
            let held = event.modifiers;
            this.pressed.retain(|(trigger, _)| match trigger {
                Trigger::Modifiers(required) => contains(held, *required),
                _ => true,
            });
            let active: Vec<_> = this
                .shortcuts
                .iter()
                .filter(|shortcut| applies(shortcut, context))
                .filter_map(|shortcut| match (&shortcut.trigger, &shortcut.target) {
                    (Trigger::Modifiers(required), ShortcutTarget::Hold(target))
                        if contains(held, *required) =>
                    {
                        Some((shortcut.trigger.clone(), *target))
                    }
                    _ => None,
                })
                .collect();
            for (trigger, target) in active {
                if !this.pressed.iter().any(|(pressed, _)| *pressed == trigger) {
                    this.pressed.push((trigger, target));
                }
            }
            this.sync(cx);
        })
    }

    pub fn mouse_down(context: &str, button: MouseButton, cx: &mut App) -> bool {
        cx.update_global(|this: &mut Self, cx| {
            let Some((trigger, target)) =
                this.hold(context, |trigger| *trigger == Trigger::MouseButton(button))
            else {
                return false;
            };
            this.press(trigger, target, cx);
            true
        })
    }

    pub fn mouse_up(button: MouseButton, cx: &mut App) -> bool {
        cx.update_global(|this: &mut Self, cx| {
            this.release(|trigger| *trigger == Trigger::MouseButton(button), cx)
        })
    }

    pub fn pen_eraser(context: &str, active: bool, cx: &mut App) {
        cx.update_global(|this: &mut Self, cx| {
            let pressed = this
                .pressed
                .iter()
                .any(|(trigger, _)| *trigger == Trigger::PenEraser);
            if active == pressed {
                return;
            }
            if !active {
                this.release(|trigger| *trigger == Trigger::PenEraser, cx);
            } else if let Some((trigger, target)) =
                this.hold(context, |trigger| *trigger == Trigger::PenEraser)
            {
                this.press(trigger, target, cx);
            }
        })
    }

    pub fn release_all(cx: &mut App) {
        cx.update_global(|this: &mut Self, cx| {
            this.pressed.clear();
            cx.global_mut::<ToolManager>().clear();
        })
    }

    pub fn freeze(cx: &mut App) {
        cx.global_mut::<Self>().frozen = true;
    }

    pub fn thaw(cx: &mut App) {
        cx.update_global(|this: &mut Self, cx| {
            this.frozen = false;
            this.sync(cx);
        })
    }

    fn hold(
        &self,
        context: &str,
        matches: impl Fn(&Trigger) -> bool,
    ) -> Option<(Trigger, HoldTarget)> {
        self.shortcuts
            .iter()
            .find_map(|shortcut| match &shortcut.target {
                ShortcutTarget::Hold(target)
                    if applies(shortcut, context) && matches(&shortcut.trigger) =>
                {
                    Some((shortcut.trigger.clone(), *target))
                }
                _ => None,
            })
    }

    fn press(&mut self, trigger: Trigger, target: HoldTarget, cx: &mut App) {
        if !self.pressed.iter().any(|(pressed, _)| *pressed == trigger) {
            self.pressed.push((trigger, target));
            self.sync(cx);
        }
    }

    fn release(&mut self, matches: impl Fn(&Trigger) -> bool, cx: &mut App) -> bool {
        let before = self.pressed.len();
        self.pressed.retain(|(trigger, _)| !matches(trigger));
        if self.pressed.len() == before {
            return false;
        }
        self.sync(cx);
        true
    }

    fn sync(&self, cx: &mut App) {
        if self.frozen {
            return;
        }
        let tools = cx.global_mut::<ToolManager>();
        let keep = tools
            .stack()
            .iter()
            .zip(&self.pressed)
            .take_while(|(current, (_, wanted))| *current == wanted)
            .count();
        while tools.stack().len() > keep {
            tools.pop();
        }
        for (_, target) in &self.pressed[keep..] {
            tools.push(*target);
        }
    }
}

pub fn init(cx: &mut App) {
    let (shortcuts, invalid) = load(cx);
    cx.set_global(ShortcutManager {
        shortcuts,
        invalid,
        pressed: Vec::new(),
        frozen: false,
        base: cx.key_bindings().borrow().bindings().cloned().collect(),
    });
    for entry in &cx.global::<ShortcutManager>().invalid {
        eprintln!(
            "shortcuts.json: {} {}: {}",
            entry.context.as_deref().unwrap_or(""),
            entry.trigger,
            entry.reason
        );
    }
    apply(cx);
    cx.on_keyboard_layout_change(apply).detach();
}

pub fn reload(cx: &mut App) {
    let (shortcuts, invalid) = load(cx);
    let manager = cx.global_mut::<ShortcutManager>();
    manager.shortcuts = shortcuts;
    manager.invalid = invalid;
    manager.pressed.clear();
    apply(cx);
}

fn defaults(os: OperatingSystem) -> Vec<Shortcut> {
    let pan = ShortcutTarget::Hold(HoldTarget::Pan);
    [
        ("space", pan.clone()),
        ("mouse-middle", pan),
        ("alt", ShortcutTarget::Hold(HoldTarget::Eyedropper)),
        ("pen-eraser", ShortcutTarget::Hold(HoldTarget::Eraser)),
        ("secondary-=", command(ZoomIn::name_for_type())),
        ("secondary--", command(ZoomOut::name_for_type())),
        ("secondary-0", command(ActualSize::name_for_type())),
        ("b", command(BrushTool::name_for_type())),
        ("e", command(EraserTool::name_for_type())),
        ("i", command(EyedropperTool::name_for_type())),
        ("z", command(ZoomTool::name_for_type())),
        ("r", command(RotateTool::name_for_type())),
        ("h", command(HandTool::name_for_type())),
        ("v", command(MoveTool::name_for_type())),
        ("m", command(SelectTool::name_for_type())),
        ("g", command(FillTool::name_for_type())),
        ("secondary-t", command(TransformTool::name_for_type())),
        ("w", command(LiquifyTool::name_for_type())),
        ("u", command(SymmetryTool::name_for_type())),
        ("shift-u", command(ToggleSymmetry::name_for_type())),
        ("secondary-d", command(Deselect::name_for_type())),
        ("enter", command(ApplyTransform::name_for_type())),
        ("escape", command(CancelTransform::name_for_type())),
        ("x", command(SwapColors::name_for_type())),
        ("c", command(ToggleTransparent::name_for_type())),
    ]
    .into_iter()
    .map(|(trigger, target)| Shortcut {
        trigger: parse_trigger(trigger, os).expect("default shortcut"),
        target,
        context: Some(CANVAS.into()),
    })
    .chain(
        [
            ("secondary-n", command(NewDocument::name_for_type())),
            ("secondary-o", command(OpenFile::name_for_type())),
            ("secondary-,", command(OpenSettings::name_for_type())),
            ("secondary-z", command(Undo::name_for_type())),
            ("secondary-shift-z", command(Redo::name_for_type())),
            ("secondary-c", command(CopyPixels::name_for_type())),
            ("secondary-v", command(PastePixels::name_for_type())),
            ("cmd-q", command(Quit::name_for_type())),
        ]
        .into_iter()
        .filter(|(trigger, _)| os == OperatingSystem::Mac || !trigger.starts_with("cmd-"))
        .map(|(trigger, target)| Shortcut {
            trigger: parse_trigger(trigger, os).expect("default shortcut"),
            target,
            context: None,
        }),
    )
    .collect()
}

fn command(action: &'static str) -> ShortcutTarget {
    ShortcutTarget::Command {
        action: action.into(),
        data: None,
    }
}

fn load(cx: &App) -> (Vec<Shortcut>, Vec<InvalidShortcut>) {
    let os = cx.platform_info().os;
    let mut shortcuts = defaults(os);
    let mut invalid = Vec::new();
    let mut user: Vec<(SharedString, Shortcut)> = Vec::new();

    for (context, source, value) in read_file(&mut invalid) {
        match parse_entry(&context, &source, &value, os, cx) {
            Ok((trigger, target)) => {
                let same = |shortcut: &Shortcut| {
                    shortcut.context == context && shortcut.trigger == trigger
                };
                shortcuts.retain(|shortcut| !same(shortcut));
                user.retain(|(_, shortcut)| !same(shortcut));
                if let Some(target) = target {
                    user.push((
                        source,
                        Shortcut {
                            trigger,
                            target,
                            context,
                        },
                    ));
                }
            }
            Err(reason) => invalid.push(InvalidShortcut {
                context,
                trigger: source,
                reason,
            }),
        }
    }

    for (source, shortcut) in user {
        if shortcuts.iter().any(|other| conflicts(other, &shortcut)) {
            invalid.push(InvalidShortcut {
                context: shortcut.context,
                trigger: source,
                reason: "conflicts with another shortcut".into(),
            });
        } else {
            shortcuts.push(shortcut);
        }
    }

    (shortcuts, invalid)
}

fn read_file(
    invalid: &mut Vec<InvalidShortcut>,
) -> Vec<(Option<SharedString>, SharedString, Value)> {
    let Some(path) = shortcuts_path() else {
        return Vec::new();
    };
    let file_error = |reason: String| InvalidShortcut {
        context: None,
        trigger: SharedString::default(),
        reason: reason.into(),
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            invalid.push(file_error(format!("{}: {error}", path.display())));
            return Vec::new();
        }
    };
    let contexts = match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(contexts)) => contexts,
        Ok(_) => {
            invalid.push(file_error("expected an object of contexts".into()));
            return Vec::new();
        }
        Err(error) => {
            invalid.push(file_error(error.to_string()));
            return Vec::new();
        }
    };

    let mut entries = Vec::new();
    for (context, triggers) in contexts {
        let context = (!context.is_empty()).then(|| SharedString::from(context));
        let Value::Object(triggers) = triggers else {
            invalid.push(InvalidShortcut {
                context,
                trigger: SharedString::default(),
                reason: "expected an object of shortcuts".into(),
            });
            continue;
        };
        for (trigger, value) in triggers {
            entries.push((context.clone(), trigger.into(), value));
        }
    }
    entries
}

fn shortcuts_path() -> Option<PathBuf> {
    dirs::config_dir().map(|dir| dir.join("Ciart Studio").join("shortcuts.json"))
}

fn parse_entry(
    context: &Option<SharedString>,
    source: &str,
    value: &Value,
    os: OperatingSystem,
    cx: &App,
) -> Result<(Trigger, Option<ShortcutTarget>), SharedString> {
    let trigger = parse_trigger(source, os)?;
    let target = match value {
        Value::Null => None,
        Value::String(action) => Some(ShortcutTarget::Command {
            action: action.clone().into(),
            data: None,
        }),
        Value::Array(items) => match items.as_slice() {
            [Value::String(action), data] => Some(ShortcutTarget::Command {
                action: action.clone().into(),
                data: Some(data.clone()),
            }),
            _ => return Err("expected [action, data]".into()),
        },
        Value::Object(fields) if fields.len() == 1 => {
            match fields.get("hold").and_then(Value::as_str) {
                Some("pan") => Some(ShortcutTarget::Hold(HoldTarget::Pan)),
                Some("eyedropper") => Some(ShortcutTarget::Hold(HoldTarget::Eyedropper)),
                Some("eraser") => Some(ShortcutTarget::Hold(HoldTarget::Eraser)),
                Some(other) => return Err(format!("unknown hold target {other}").into()),
                None => return Err("expected {\"hold\": target}".into()),
            }
        }
        _ => return Err("expected an action, {\"hold\": target} or null".into()),
    };
    if let Some(ShortcutTarget::Command { action, data }) = &target {
        let Trigger::Keystroke(keystroke) = &trigger else {
            return Err("commands take a keystroke".into());
        };
        binding(keystroke, action, data, context, os, cx)
            .map_err(|error| SharedString::from(error.to_string()))?;
    }
    Ok((trigger, target))
}

fn parse_trigger(source: &str, os: OperatingSystem) -> Result<Trigger, SharedString> {
    let button = match source {
        "pen-barrel" => return Ok(Trigger::PenBarrel),
        "pen-eraser" => return Ok(Trigger::PenEraser),
        "mouse-left" => MouseButton::Left,
        "mouse-right" => MouseButton::Right,
        "mouse-middle" => MouseButton::Middle,
        "mouse-back" => MouseButton::Navigate(NavigationDirection::Back),
        "mouse-forward" => MouseButton::Navigate(NavigationDirection::Forward),
        _ => {
            let keystroke = Keystroke::parse_with_os(source, os)
                .map_err(|error| SharedString::from(error.to_string()))?;
            let mut modifiers = keystroke.modifiers;
            match keystroke.key.as_str() {
                "shift" => modifiers.shift = true,
                "control" => modifiers.control = true,
                "alt" => modifiers.alt = true,
                "platform" => modifiers.platform = true,
                "function" => modifiers.function = true,
                _ => return Ok(Trigger::Keystroke(keystroke)),
            }
            return Ok(Trigger::Modifiers(modifiers));
        }
    };
    Ok(Trigger::MouseButton(button))
}

fn binding(
    keystroke: &Keystroke,
    action: &str,
    data: &Option<Value>,
    context: &Option<SharedString>,
    os: OperatingSystem,
    cx: &App,
) -> Result<KeyBinding> {
    let action = cx.build_action(action, data.clone())?;
    let predicate = context
        .as_deref()
        .map(KeyBindingContextPredicate::parse)
        .transpose()?
        .map(Rc::new);
    Ok(KeyBinding::load(
        &keystroke.unparse(os),
        action,
        predicate,
        false,
        None,
        cx,
    )?)
}

fn apply(cx: &mut App) {
    let os = cx.platform_info().os;
    let mut bindings = cx.global::<ShortcutManager>().base.clone();
    for shortcut in &cx.global::<ShortcutManager>().shortcuts {
        let (Trigger::Keystroke(keystroke), ShortcutTarget::Command { action, data }) =
            (&shortcut.trigger, &shortcut.target)
        else {
            continue;
        };
        match binding(keystroke, action, data, &shortcut.context, os, cx) {
            Ok(binding) => bindings.push(binding),
            Err(error) => eprintln!("binding {action}: {error:#}"),
        }
    }
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
}

fn applies(shortcut: &Shortcut, context: &str) -> bool {
    shortcut.context.as_deref().is_none_or(|own| own == context)
}

fn conflicts(a: &Shortcut, b: &Shortcut) -> bool {
    let overlap = a.context.is_none() || b.context.is_none() || a.context == b.context;
    let command = |shortcut: &Shortcut| matches!(shortcut.target, ShortcutTarget::Command { .. });
    a.trigger == b.trigger && (overlap || command(a) != command(b))
}

fn contains(held: Modifiers, required: Modifiers) -> bool {
    (!required.control || held.control)
        && (!required.alt || held.alt)
        && (!required.shift || held.shift)
        && (!required.platform || held.platform)
        && (!required.function || held.function)
}
