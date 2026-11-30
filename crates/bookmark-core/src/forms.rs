//! Form filling: listing a document's fields and changing their values.
//!
//! Fields are AcroForm widgets. MuPDF updates their appearance when a value
//! changes, so the rendered page always shows what was entered. Like
//! annotations, every change is one undoable step and is saved with the file.
//! JavaScript (calculations, validation) is not run.

use anyhow::{Context, Result, bail};
use mupdf::pdf::{FieldFlags, PdfObject, PdfPage, PdfWidget, WidgetType};

use crate::doc::Doc;

#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    Text { multiline: bool, password: bool },
    Checkbox,
    /// One option of a radio group (each option is its own widget).
    Radio,
    /// A dropdown (`combo`) or list box, with its choices.
    Choice { options: Vec<String>, combo: bool },
    /// Push buttons, signatures, and other non-fillable widgets.
    Other,
}

#[derive(Debug, Clone)]
pub struct Field {
    /// The widget's PDF object number.
    pub id: i32,
    pub page: usize,
    pub kind: FieldKind,
    /// `[x0, y0, x1, y1]` in page space.
    pub rect: [f32; 4],
    /// Fully qualified field name, e.g. `applicant.email`.
    pub name: String,
    /// The tooltip the form's author gave the field, if any.
    pub label: String,
    /// Text for text fields and dropdowns; for checkboxes and radios, the
    /// selected state's name (`Off` when unselected).
    pub value: String,
    /// Checkboxes and radios: the state name that means "this one is on".
    pub on_state: Option<String>,
    pub read_only: bool,
    pub required: bool,
    /// Text size from the field's default appearance (`0.0` = auto-fit to the field).
    pub font_size: f32,
}

impl Field {
    pub fn is_on(&self) -> bool {
        self.on_state.as_deref().is_some_and(|on| on == self.value)
    }
}

impl Doc {
    /// List the fillable fields on one page.
    pub fn fields(&self, page: usize) -> Result<Vec<Field>> {
        page_fields(&self.inner.load_pdf_page(page as i32)?, page)
    }

    /// Set a field's value: the text for text fields and dropdowns, or the
    /// state name for checkboxes and radios (`"Off"` to clear).
    pub fn set_field(&mut self, page: usize, id: i32, value: &str) -> Result<()> {
        self.operation("Fill in", |doc| {
            let mut pdf_page = doc.inner.load_pdf_page(page as i32)?;
            let mut widget = pdf_page.widgets().find(|w| w.xref().ok() == Some(id)).context("field not found")?;
            if widget.is_readonly()? {
                bail!("this field is read-only");
            }
            let group_name = matches!(widget.r#type()?, WidgetType::RadioButton | WidgetType::Checkbox)
                .then(|| widget.name().ok().flatten())
                .flatten();

            if !widget.set_value(&mut doc.inner, value, true)? {
                bail!("the form rejected this value");
            }

            // MuPDF only updates the clicked widget's on/off state. Propagate the
            // value to sibling widgets in the same radio/checkbox group so the
            // matching option turns on and all others turn off.
            if let Some(group) = group_name {
                for mut sibling in pdf_page
                    .widgets()
                    .filter(|w| w.xref().ok() != Some(id) && w.name().ok().flatten().as_deref() == Some(group.as_str()))
                {
                    sibling.set_value(&mut doc.inner, value, true)?;
                }
            }
            pdf_page.update()?;
            Ok(())
        })
    }

    /// Clear every editable field back to its default value. Returns the pages that changed.
    pub fn reset_form(&mut self) -> Result<Vec<usize>> {
        let mut changed_pages = Vec::new();
        self.operation("Reset form", |doc| {
            for page_idx in 0..doc.inner.page_count()? {
                let mut page = doc.inner.load_pdf_page(page_idx)?;
                let mut page_changed = false;
                for mut widget in page.widgets() {
                    if !widget.is_readonly().unwrap_or(true) {
                        widget.reset(&mut doc.inner)?;
                        page_changed = true;
                    }
                }
                if page_changed {
                    page.update()?;
                    changed_pages.push(page_idx as usize);
                }
            }
            Ok(())
        })?;
        Ok(changed_pages)
    }
}

pub(crate) fn page_fields(page: &PdfPage, page_index: usize) -> Result<Vec<Field>> {
    let mut fields = Vec::new();
    for widget in page.widgets() {
        let Ok(widget_type) = widget.r#type() else { continue };
        let flags = widget.field_flags().unwrap_or(FieldFlags::empty());
        let dict = widget.annotation().object();
        let kind = match widget_type {
            WidgetType::Text => FieldKind::Text {
                multiline: flags.contains(FieldFlags::MULTILINE),
                password: flags.contains(FieldFlags::PASSWORD),
            },
            WidgetType::Checkbox => FieldKind::Checkbox,
            WidgetType::RadioButton => FieldKind::Radio,
            WidgetType::Combobox | WidgetType::Listbox => FieldKind::Choice {
                options: choice_options(&dict),
                combo: widget_type == WidgetType::Combobox,
            },
            _ => FieldKind::Other,
        };
        let on_state = matches!(kind, FieldKind::Checkbox | FieldKind::Radio)
            .then(|| extract_on_state(&dict))
            .flatten();
        let rect = widget.annotation().rect()?;
        let font_size = widget.annotation().default_appearance().ok().flatten().map_or(0.0, |da| da.size);

        fields.push(Field {
            id: widget.xref()?,
            page: page_index,
            kind,
            rect: [rect.x0, rect.y0, rect.x1, rect.y1],
            name: widget.name().ok().flatten().unwrap_or_default(),
            label: widget.label().ok().flatten().unwrap_or_default(),
            value: read_field_value(&widget, &dict),
            on_state,
            read_only: flags.contains(FieldFlags::READ_ONLY),
            required: flags.contains(FieldFlags::REQUIRED),
            font_size,
        });
    }
    Ok(fields)
}

/// A checkbox or radio is "on" when its appearance state (`/AS`) equals its on-state.
fn read_field_value(widget: &PdfWidget, dict: &PdfObject) -> String {
    match widget.r#type() {
        Ok(WidgetType::Checkbox | WidgetType::RadioButton) => {
            dict.get_dict("AS").ok().flatten().and_then(|name| pdf_name_string(&name)).unwrap_or_else(|| "Off".into())
        }
        _ => widget.value().ok().flatten().unwrap_or_default(),
    }
}

/// Extract the name of the "on" appearance (any key other than `Off`) from `/AP /N`.
fn extract_on_state(dict: &PdfObject) -> Option<String> {
    let normal_appearances = dict.get_dict("AP").ok()??.get_dict("N").ok()??;
    // `len()` only counts PDF arrays, so walk dictionary keys until they run out.
    (0..)
        .map_while(|idx| normal_appearances.get_dict_key(idx).ok().flatten())
        .filter_map(|key| pdf_name_string(&key))
        .find(|key| key != "Off")
}

/// Extract a choice field's display options from `/Opt` (strings or `[export, display]` pairs).
fn choice_options(dict: &PdfObject) -> Vec<String> {
    let Some(opt_array) = dict.get_dict_inheritable("Opt").ok().flatten() else {
        return Vec::new();
    };
    let len = opt_array.len().unwrap_or(0) as i32;
    (0..len)
        .filter_map(|idx| opt_array.get_array(idx).ok().flatten())
        .filter_map(|entry| match entry.is_array().unwrap_or(false) {
            true => entry.get_array(1).ok().flatten().and_then(|display| pdf_text_string(&display)),
            false => pdf_text_string(&entry),
        })
        .collect()
}

fn pdf_name_string(obj: &PdfObject) -> Option<String> {
    obj.as_name().ok().map(|name| String::from_utf8_lossy(&name).into_owned())
}

fn pdf_text_string(obj: &PdfObject) -> Option<String> {
    obj.as_string().ok()
}
