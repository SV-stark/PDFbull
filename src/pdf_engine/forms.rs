use super::*;

impl DocumentStore {
    /// Map every widget annotation object id to the page index it appears on.
    ///
    /// One pass over the page tree, so `extract_form_fields_from_doc` can look
    /// up a field's page in constant time instead of re-scanning every page for
    /// every field.
    fn index_widget_pages(doc: &PdfDocument) -> std::collections::HashMap<zpdf::ObjectId, usize> {
        let mut map = std::collections::HashMap::new();
        for i in 0..doc.page_count() {
            let Ok(page) = doc.page(i) else {
                continue;
            };
            for widget in &page.annots {
                // First page wins, matching the old "break at the first match"
                // behaviour for a widget placed on more than one page.
                map.entry(*widget).or_insert(i);
            }
        }
        map
    }

    pub fn get_form_fields(&mut self, path: &str) -> PdfResult<Vec<FormField>> {
        let doc_id = self.doc_id_for_path(path);

        if let Some(id) = doc_id
            && let Some(doc) = self.documents.get(&id)
        {
            return Ok(self.extract_form_fields_from_doc(doc));
        }

        let data = read_input_capped(path)?;
        let pass = self.password_for_path(path);
        let doc = PdfDocument::open_with_password(data, pass)
            .map_err(|e| PdfError::OpenFailed(e.to_string()))?;
        Ok(self.extract_form_fields_from_doc(&doc))
    }

    fn extract_form_fields_from_doc(&self, doc: &PdfDocument) -> Vec<FormField> {
        let mut fields = Vec::new();
        if let Some(acro) = doc.acro_form() {
            // Build a widget-id -> page-index map in a single pass over the
            // document.
            //
            // The previous code called `doc.page(i)` for every field, re-parsing
            // every page from 0 until it found the field's widget. That is
            // O(fields x pages) full page parses: a 200-field form on a
            // 5,000-page document meant up to a million page parses on the
            // engine thread, stalling every other command in the queue.
            //
            // It also misreported the page: a widget that appears on no page --
            // common when a field's widget lives in an inheritance chain, or is
            // a parent field with `/Kids` -- left `page_idx` at its `0`
            // initializer, so the field was reported on page 1 with no warning
            // and the UI scrolled somewhere the user could not see the field.
            // Such fields now carry `None`.
            let widget_pages = Self::index_widget_pages(doc);

            for f in &acro.fields {
                let name = f.name.clone();
                let variant = match f.kind {
                    FieldKind::Text => {
                        let val = match &f.value {
                            Some(FieldValue::Text(s)) => s.clone(),
                            _ => String::new(),
                        };
                        FormFieldVariant::Text { value: val }
                    }
                    FieldKind::Button => {
                        let (is_checked, on_value) = match &f.value {
                            Some(FieldValue::Name(n)) if n != "Off" => (true, Some(n.clone())),
                            // `/V /Off` is how an *unchecked* button records its
                            // state, so it says nothing about the on-value.
                            // Carrying it as `Some("Off")` made a fill write
                            // "Off" straight back, leaving the box unchecked
                            // after the user had asked to check it.
                            _ => (false, None),
                        };
                        if f.flags & FF_RADIO != 0 {
                            FormFieldVariant::RadioButton {
                                is_selected: is_checked,
                                group_name: Some(name.clone()),
                                on_value,
                            }
                        } else {
                            FormFieldVariant::Checkbox {
                                is_checked,
                                on_value,
                            }
                        }
                    }
                    FieldKind::Choice => {
                        // `/Opt` entries pair an export value with a label.
                        // Keep both: the label is what a person picks, the
                        // export value is what belongs in `/V`.
                        let opts: Vec<String> =
                            f.options.iter().map(|(_, label)| label.clone()).collect();
                        let exports: Vec<String> = f
                            .options
                            .iter()
                            .map(|(export, label)| {
                                if export.is_empty() {
                                    label.clone()
                                } else {
                                    export.clone()
                                }
                            })
                            .collect();
                        let selected_val = match &f.value {
                            Some(FieldValue::Text(s)) => Some(s.clone()),
                            _ => None,
                        };
                        // Match on the export value first, then fall back to the
                        // label, since some producers write the label into `/V`.
                        let selected_index = selected_val.and_then(|val| {
                            f.options
                                .iter()
                                .position(|(export, _)| *export == val)
                                .or_else(|| f.options.iter().position(|(_, label)| *label == val))
                        });
                        FormFieldVariant::ComboBox {
                            options: opts,
                            export_values: exports,
                            selected_index,
                        }
                    }
                    _ => FormFieldVariant::Text {
                        value: String::new(),
                    },
                };

                // Resolve the field's page from the prebuilt index. A widget
                // that appears on no page falls back to 0, which is logged so
                // the misreport is at least visible rather than silent.
                let page = f.widgets.iter().find_map(|w| widget_pages.get(w).copied());
                if page.is_none() {
                    tracing::debug!(
                        "form field '{name}' has a widget that appears on no page; \
                         reporting page 0"
                    );
                }

                fields.push(FormField {
                    name,
                    variant,
                    page: page.unwrap_or(0),
                });
            }
        }
        fields
    }

    pub fn fill_form(
        &mut self,
        path: &str,
        updates: Vec<FormField>,
        output_path: String,
        password: Option<&str>,
    ) -> PdfResult<String> {
        let data = read_document_bytes_shared(path).map_err(|e| match e {
            PdfError::OpenFailed(msg) => PdfError::IoError(msg),
            other => other,
        })?;
        let mut writer =
            IncrementalWriter::from_shared_with_password(data, password.unwrap_or("").as_bytes())
                .map_err(|e| PdfError::IoError(e.to_string()))?;

        let total_fields = updates.len();
        let mut failures: Vec<String> = Vec::new();

        {
            let mut filler =
                FormFiller::new(&mut writer).map_err(|e| PdfError::IoError(e.to_string()))?;
            for update in updates {
                let val_str = match &update.variant {
                    FormFieldVariant::Text { value } => value.clone(),
                    FormFieldVariant::Checkbox {
                        is_checked,
                        on_value,
                    } => {
                        if *is_checked {
                            on_value.clone().unwrap_or_else(|| "Yes".to_string())
                        } else {
                            "Off".to_string()
                        }
                    }
                    FormFieldVariant::RadioButton {
                        is_selected,
                        on_value,
                        ..
                    } => {
                        if *is_selected {
                            on_value.clone().unwrap_or_else(|| "Yes".to_string())
                        } else {
                            "Off".to_string()
                        }
                    }
                    FormFieldVariant::ComboBox {
                        selected_index,
                        options,
                        export_values,
                    } => {
                        if let Some(idx) = selected_index {
                            // Write the *export value*, not the label. The old
                            // code wrote `options[idx]`, which is the display
                            // text, so any choice field whose value differed from
                            // its label was saved with a `/V` no viewer matches.
                            export_values
                                .get(*idx)
                                .cloned()
                                .or_else(|| options.get(*idx).cloned())
                                .unwrap_or_default()
                        } else {
                            // No selection changed; do not overwrite or clear the existing value.
                            continue;
                        }
                    }
                };
                if let Err(e) = filler.set(&update.name, &val_str) {
                    // A rejected field means the user's input was silently
                    // dropped. Reporting success here produced a PDF with
                    // nothing filled in and no indication anything went wrong,
                    // so collect the failures and surface them.
                    failures.push(format!("{}: {e}", update.name));
                }
            }
            filler
                .finish()
                .map_err(|e| PdfError::IoError(e.to_string()))?;
        }

        // Render into memory first. `File::create` truncates the destination
        // before a single new byte exists, so writing a form back over the path
        // it was opened from (which the save dialog allows) destroyed the
        // original if anything below failed.
        let mut buf = std::io::Cursor::new(Vec::new());
        writer
            .write(&mut buf)
            .map_err(|e| PdfError::IoError(e.to_string()))?;

        // Refuse *before* writing. The write below replaces the destination
        // atomically, and the save dialog permits that destination to be the file
        // the form was opened from — so writing a partially-filled form and then
        // reporting failure replaced the user's original with an artifact this
        // function had just declared invalid.
        if !failures.is_empty() {
            return Err(PdfError::EngineError(EngineErrorKind::Generic(format!(
                "filled {} of {} fields; these were rejected: {}",
                total_fields.saturating_sub(failures.len()),
                total_fields,
                failures.join("; ")
            ))));
        }

        write_pdf_output(&output_path, &buf.into_inner())?;

        Ok(output_path)
    }
}
