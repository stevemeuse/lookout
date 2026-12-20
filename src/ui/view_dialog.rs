//! The dialog that makes a custom view or changes one: its name and grid size.

use gtk::prelude::*;

use super::layout;

/// The grid sizes a view can have: the fixed layouts.
pub fn sizes() -> impl Iterator<Item = (&'static str, &'static str)> {
    layout::LAYOUTS.into_iter().filter(|(value, _)| *value != "auto")
}

/// Ask for a view's name and size. `on_save` gets them; the dialog closes.
pub fn show(
    parent: &impl IsA<gtk::Window>,
    title: &str,
    save_label: &str,
    name: &str,
    size: &str,
    on_save: impl Fn(String, String) + 'static,
) {
    let values: Vec<&str> = sizes().map(|(value, _)| value).collect();
    let labels: Vec<String> = sizes().map(|(_, label)| label.replace('_', "")).collect();
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();

    let entry = gtk::Entry::builder().text(name).hexpand(true).activates_default(true).build();
    let size_list = gtk::DropDown::from_strings(&label_refs);
    size_list.set_selected(values.iter().position(|v| *v == size).unwrap_or(0) as u32);
    let note = gtk::Label::builder()
        .label("Rows × columns. Then drag cameras from the camera list onto the grid.")
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label", "caption"])
        .build();

    let grid = gtk::Grid::builder().row_spacing(8).column_spacing(12).build();
    for (row, (label, field)) in
        [("Name", entry.upcast_ref::<gtk::Widget>()), ("Grid", size_list.upcast_ref())]
            .into_iter()
            .enumerate()
    {
        grid.attach(&gtk::Label::builder().label(label).xalign(1.0).build(), 0, row as i32, 1, 1);
        grid.attach(field, 1, row as i32, 1, 1);
    }
    grid.attach(&note, 1, 2, 1, 1);

    let cancel = gtk::Button::with_label("Cancel");
    let save = gtk::Button::builder().label(save_label).css_classes(["suggested-action"]).build();
    let buttons = gtk::Box::builder().spacing(8).halign(gtk::Align::End).build();
    buttons.append(&cancel);
    buttons.append(&save);
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(14)
        .margin_start(18)
        .margin_end(18)
        .margin_top(18)
        .margin_bottom(18)
        .build();
    content.append(&grid);
    content.append(&buttons);

    let window = gtk::Window::builder()
        .title(title)
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .default_width(380)
        .default_widget(&save)
        .child(&content)
        .build();

    // An empty name is not allowed.
    save.set_sensitive(!entry.text().trim().is_empty());
    entry.connect_changed({
        let save = save.clone();
        move |entry| save.set_sensitive(!entry.text().trim().is_empty())
    });
    save.connect_clicked({
        let (window, entry, size_list) = (window.clone(), entry.clone(), size_list.clone());
        move |_| {
            let name = entry.text().trim().to_string();
            let Some(size) = values.get(size_list.selected() as usize) else { return };
            if !name.is_empty() {
                window.close();
                on_save(name, size.to_string());
            }
        }
    });
    cancel.connect_clicked({
        let window = window.clone();
        move |_| window.close()
    });
    window.present();
    entry.grab_focus();
}
