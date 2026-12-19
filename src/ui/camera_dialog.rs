//! Dialog for adding a camera or editing its login.
//!
//! The dialog does not save anything itself: `on_save` gets the entered
//! fields and a handle to show progress or an error, and closes it when done.

use std::rc::Rc;

use gtk::prelude::*;

pub struct Fields {
    pub name: String,
    pub address: String,
    pub username: String,
    /// Empty when editing means "keep the saved password".
    pub password: String,
}

pub struct Options<'a> {
    pub title: &'a str,
    pub save_label: &'a str,
    pub name: &'a str,
    pub address: &'a str,
    /// Discovered cameras have a fixed address.
    pub address_editable: bool,
    pub username: &'a str,
    /// Editing: an empty password keeps the saved one.
    pub password_optional: bool,
    /// Shown above the fields, e.g. why the dialog opened.
    pub note: Option<&'a str>,
}

#[derive(Clone)]
pub struct Handle {
    window: gtk::Window,
    error: gtk::Label,
    save: gtk::Button,
    spinner: gtk::Spinner,
}

impl Handle {
    pub fn set_busy(&self, busy: bool) {
        self.save.set_sensitive(!busy);
        self.spinner.set_visible(busy);
        self.spinner.set_spinning(busy);
        if busy {
            self.error.set_visible(false);
        }
    }

    pub fn set_error(&self, message: &str) {
        self.set_busy(false);
        self.error.set_label(message);
        self.error.set_visible(true);
    }

    pub fn close(&self) {
        self.window.close();
    }
}

pub fn show(parent: &impl IsA<gtk::Window>, options: Options, on_save: impl Fn(Fields, Handle) + 'static) {
    let name = gtk::Entry::builder().text(options.name).hexpand(true).build();
    let address = gtk::Entry::builder()
        .text(options.address)
        .placeholder_text("IP address or rtsp:// URL")
        .sensitive(options.address_editable)
        .build();
    let username = gtk::Entry::builder().text(options.username).build();
    let password = gtk::PasswordEntry::builder()
        .show_peek_icon(true)
        .placeholder_text(if options.password_optional { "Unchanged" } else { "" })
        .build();

    let grid = gtk::Grid::builder().row_spacing(8).column_spacing(12).build();
    for (row, (label, field)) in [
        ("Name", name.upcast_ref::<gtk::Widget>()),
        ("Address", address.upcast_ref()),
        ("User name", username.upcast_ref()),
        ("Password", password.upcast_ref()),
    ]
    .into_iter()
    .enumerate()
    {
        let label = gtk::Label::builder().label(label).xalign(1.0).build();
        grid.attach(&label, 0, row as i32, 1, 1);
        grid.attach(field, 1, row as i32, 1, 1);
    }

    let error = gtk::Label::builder()
        .wrap(true)
        .xalign(0.0)
        .visible(false)
        .css_classes(["error"])
        .build();
    let spinner = gtk::Spinner::builder().visible(false).build();
    let cancel = gtk::Button::with_label("Cancel");
    let save = gtk::Button::builder()
        .label(options.save_label)
        .css_classes(["suggested-action"])
        .build();
    let buttons = gtk::Box::builder().spacing(8).halign(gtk::Align::End).build();
    buttons.append(&spinner);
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
    if let Some(note) = options.note {
        content.append(&gtk::Label::builder().label(note).wrap(true).xalign(0.0).build());
    }
    content.append(&grid);
    content.append(&error);
    content.append(&buttons);

    let window = gtk::Window::builder()
        .title(options.title)
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .default_width(420)
        .child(&content)
        .build();

    // Focus the first empty field, else the password.
    let focus: gtk::Widget = if name.text().is_empty() {
        name.clone().upcast()
    } else if address.text().is_empty() {
        address.clone().upcast()
    } else {
        password.clone().upcast()
    };
    let password_entry = password.clone();

    let handle = Handle { window: window.clone(), error: error.clone(), save: save.clone(), spinner };
    let password_optional = options.password_optional;
    let submit = Rc::new(move || {
        let fields = Fields {
            name: name.text().trim().to_string(),
            address: address.text().trim().to_string(),
            username: username.text().trim().to_string(),
            password: password.text().to_string(),
        };
        let missing = if fields.name.is_empty() {
            Some("Enter a name for the camera.")
        } else if fields.address.is_empty() {
            Some("Enter the camera's address.")
        } else if fields.username.is_empty() {
            Some("Enter the user name.")
        } else if fields.password.is_empty() && !password_optional {
            Some("Enter the password.")
        } else {
            None
        };
        match missing {
            Some(message) => handle.set_error(message),
            None => on_save(fields, handle.clone()),
        }
    });

    save.connect_clicked({
        let submit = submit.clone();
        move |_| submit()
    });
    cancel.connect_clicked({
        let window = window.clone();
        move |_| window.close()
    });
    // Enter in the password field saves.
    password_entry.connect_activate(move |_| submit());
    window.present();
    focus.grab_focus();
}
