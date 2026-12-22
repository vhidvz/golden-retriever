//! The Windows accessibility adapter: UI Automation (COM).
//!
//! Controls are found through `IUIAutomation` property conditions (control type and name)
//! under the foreground window and operated only through semantic patterns (Invoke, Toggle,
//! SelectionItem, Value). No mouse or keyboard injection is used here.

use super::{
    AccessResult, AccessibleControl, ControlOutcome, ControlTarget, MAX_TEXT_CHARS, app_matches, bounded_text, frame_matches, guard_target,
    is_password_role, normalise_role, role_matches,
};
use crate::senses::capture;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomation2, IUIAutomationElement, IUIAutomationInvokePattern, IUIAutomationSelectionItemPattern,
    IUIAutomationTogglePattern, IUIAutomationValuePattern, TreeScope_Descendants, UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId,
    UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId, UIA_DocumentControlTypeId, UIA_EditControlTypeId, UIA_HyperlinkControlTypeId,
    UIA_InvokePatternId, UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId, UIA_RadioButtonControlTypeId,
    UIA_SelectionItemPatternId, UIA_SliderControlTypeId, UIA_TabItemControlTypeId, UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::{BSTR, Interface};

struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    fn new() -> ComGuard {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        ComGuard { uninit: hr.is_ok() }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            unsafe { CoUninitialize() };
        }
    }
}

fn automation() -> AccessResult<IUIAutomation> {
    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(|_| "accessibility_unavailable") }
}

/// Bounds a provider that stops answering; the base interface lacks the setter, the v2
/// interface has it since Windows 8.
fn set_connection_timeout(automation: &IUIAutomation) {
    if let Ok(modern) = automation.cast::<IUIAutomation2>() {
        let _ = unsafe { modern.SetConnectionTimeout(2000) };
    }
}

fn role_for_control_type(id: i32) -> &'static str {
    if id == UIA_ButtonControlTypeId.0 {
        "button"
    } else if id == UIA_CheckBoxControlTypeId.0 {
        "checkbox"
    } else if id == UIA_ComboBoxControlTypeId.0 {
        "combobox"
    } else if id == UIA_EditControlTypeId.0 {
        "text"
    } else if id == UIA_HyperlinkControlTypeId.0 {
        "link"
    } else if id == UIA_ListItemControlTypeId.0 {
        "listitem"
    } else if id == UIA_MenuItemControlTypeId.0 {
        "menuitem"
    } else if id == UIA_RadioButtonControlTypeId.0 {
        "radiobutton"
    } else if id == UIA_SliderControlTypeId.0 {
        "slider"
    } else if id == UIA_TabItemControlTypeId.0 {
        "tab"
    } else if id == UIA_DocumentControlTypeId.0 {
        "document"
    } else {
        "control"
    }
}

fn control_types_for_role(role: &str) -> Vec<i32> {
    match normalise_role(role).as_str() {
        "button" => vec![UIA_ButtonControlTypeId.0],
        "text" => vec![UIA_EditControlTypeId.0, UIA_DocumentControlTypeId.0],
        "checkbox" => vec![UIA_CheckBoxControlTypeId.0],
        "combobox" => vec![UIA_ComboBoxControlTypeId.0],
        "link" => vec![UIA_HyperlinkControlTypeId.0],
        "listitem" => vec![UIA_ListItemControlTypeId.0],
        "menuitem" => vec![UIA_MenuItemControlTypeId.0],
        "radiobutton" => vec![UIA_RadioButtonControlTypeId.0],
        "slider" => vec![UIA_SliderControlTypeId.0],
        "tab" => vec![UIA_TabItemControlTypeId.0],
        "document" => vec![UIA_DocumentControlTypeId.0],
        _ => Vec::new(),
    }
}

fn read_value(element: &IUIAutomationElement) -> Option<(String, bool)> {
    let pattern: IUIAutomationValuePattern = unsafe { element.GetCurrentPatternAs(UIA_ValuePatternId).ok()? };
    let read_only = unsafe { pattern.CurrentIsReadOnly().map(|value| value.as_bool()).unwrap_or(false) };
    let value = unsafe { pattern.CurrentValue().ok()? };
    Some((bounded_text(&value.to_string()), read_only))
}

fn control_from(element: &IUIAutomationElement, app: &str, frame: &str) -> AccessibleControl {
    let control_type = unsafe { element.CurrentControlType().map(|id| id.0).unwrap_or(0) };
    let role = role_for_control_type(control_type).to_string();
    let name = unsafe { element.CurrentName().map(|value| value.to_string()).unwrap_or_default() };
    let secure = unsafe { element.CurrentIsPassword().map(|value| value.as_bool()).unwrap_or(false) } || is_password_role(&role);
    let value = if secure { None } else { read_value(element) };
    let editable = value.as_ref().is_some_and(|(_, read_only)| !read_only);
    let text = value.and_then(|(text, _)| editable.then_some(text));
    AccessibleControl { app: app.to_string(), frame: frame.to_string(), role, name, secure, editable, text }
}

fn foreground_window() -> AccessResult<HWND> {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() { Err("unknown_target") } else { Ok(hwnd) }
}

/// Checks that the foreground window is allowed and matches the locator's app (and frame).
fn foreground_for(target: &ControlTarget) -> AccessResult<HWND> {
    let Some(foreground) = capture::foreground() else { return Err("unknown_target") };
    guard_target(&foreground.app, &foreground.title)?;
    if !app_matches(&target.app, &foreground.app) || !frame_matches(&target.frame, &foreground.title) {
        return Err("control_not_found");
    }
    foreground_window()
}

/// Builds the (name AND control type) condition and finds one element under `hwnd`.
fn find_element(automation: &IUIAutomation, hwnd: HWND, target: &ControlTarget) -> AccessResult<Option<IUIAutomationElement>> {
    let types = control_types_for_role(&target.role);
    if types.is_empty() {
        return Ok(None);
    }
    let root = match unsafe { automation.ElementFromHandle(hwnd) } {
        Ok(root) => root,
        Err(_) => return Ok(None),
    };
    let name_condition =
        unsafe { automation.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(target.name.as_str())) }.map_err(|_| "action_failed")?;
    let mut type_condition: Option<windows::Win32::UI::Accessibility::IUIAutomationCondition> = None;
    for id in types {
        let value = VARIANT::from(id);
        if let Ok(condition) = unsafe { automation.CreatePropertyCondition(UIA_ControlTypePropertyId, &value) } {
            type_condition = match type_condition {
                None => Some(condition),
                Some(previous) => unsafe { automation.CreateOrCondition(&previous, &condition) }.ok(),
            };
        }
    }
    let Some(type_condition) = type_condition else { return Err("action_failed") };
    let condition = unsafe { automation.CreateAndCondition(&name_condition, &type_condition) }.map_err(|_| "action_failed")?;
    match unsafe { root.FindFirst(TreeScope_Descendants, &condition) } {
        Ok(element) => Ok(Some(element)),
        Err(_) => Ok(None),
    }
}

fn locate(automation: &IUIAutomation, target: &ControlTarget) -> AccessResult<(IUIAutomationElement, AccessibleControl)> {
    let hwnd = foreground_for(target)?;
    let Some(element) = find_element(automation, hwnd, target)? else { return Err("control_not_found") };
    let foreground = capture::foreground().ok_or("unknown_target")?;
    let control = control_from(&element, &foreground.app, &foreground.title);
    if !role_matches(&target.role, &control.role) {
        return Err("control_not_found");
    }
    Ok((element, control))
}

pub fn available() -> bool {
    let _guard = ComGuard::new();
    automation().is_ok()
}

pub fn focused_control() -> AccessResult<Option<AccessibleControl>> {
    let Some(foreground) = capture::foreground() else { return Ok(None) };
    guard_target(&foreground.app, &foreground.title)?;
    let _guard = ComGuard::new();
    let automation = automation()?;
    set_connection_timeout(&automation);
    let element = match unsafe { automation.GetFocusedElement() } {
        Ok(element) => element,
        Err(_) => return Ok(None),
    };
    Ok(Some(control_from(&element, &foreground.app, &foreground.title)))
}

pub fn find_control(target: &ControlTarget) -> AccessResult<Option<AccessibleControl>> {
    let hwnd = foreground_for(target)?;
    let _guard = ComGuard::new();
    let automation = automation()?;
    set_connection_timeout(&automation);
    let Some(element) = find_element(&automation, hwnd, target)? else { return Ok(None) };
    let foreground = capture::foreground().ok_or("unknown_target")?;
    Ok(Some(control_from(&element, &foreground.app, &foreground.title)))
}

pub fn activate(target: &ControlTarget) -> AccessResult<ControlOutcome> {
    let _guard = ComGuard::new();
    let automation = automation()?;
    set_connection_timeout(&automation);
    let (element, control) = locate(&automation, target)?;
    if control.secure || is_password_role(&control.role) {
        return Err("secure_field");
    }
    if unsafe { element.CurrentIsEnabled().map(|value| !value.as_bool()).unwrap_or(false) } {
        return Err("action_failed");
    }
    if let Ok(pattern) = unsafe { element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) }
        && unsafe { pattern.Invoke() }.is_ok()
    {
        return Ok(ControlOutcome { event: "activated" });
    }
    if let Ok(pattern) = unsafe { element.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) }
        && unsafe { pattern.Toggle() }.is_ok()
    {
        return Ok(ControlOutcome { event: "activated" });
    }
    if let Ok(pattern) = unsafe { element.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) }
        && unsafe { pattern.Select() }.is_ok()
    {
        return Ok(ControlOutcome { event: "activated" });
    }
    Err("action_failed")
}

pub fn set_text(target: &ControlTarget, text: &str) -> AccessResult<ControlOutcome> {
    if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
        return Err("invalid_request");
    }
    let _guard = ComGuard::new();
    let automation = automation()?;
    set_connection_timeout(&automation);
    let (element, control) = locate(&automation, target)?;
    if control.secure || is_password_role(&control.role) {
        return Err("secure_field");
    }
    let pattern: IUIAutomationValuePattern = unsafe { element.GetCurrentPatternAs(UIA_ValuePatternId) }.map_err(|_| "not_editable")?;
    if unsafe { pattern.CurrentIsReadOnly().map(|value| value.as_bool()).unwrap_or(false) } {
        return Err("not_editable");
    }
    unsafe { pattern.SetValue(&BSTR::from(text)) }.map_err(|_| "action_failed")?;
    let stored = unsafe { pattern.CurrentValue() }.map_err(|_| "action_failed")?;
    if stored.to_string() != text {
        return Err("action_failed");
    }
    Ok(ControlOutcome { event: "text_set" })
}
