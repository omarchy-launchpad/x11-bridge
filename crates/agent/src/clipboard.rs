//! Plain-text X11 CLIPBOARD bridge. Owns the selection for consumer text and
//! reports text that other X11 clients copy, using XFIXES ownership events.
use crate::Result;
use x11_bridge_protocol::messages::MAX_CLIPBOARD;
use x11rb::{
    CURRENT_TIME, NONE,
    connection::{Connection, RequestConnection},
    protocol::{
        Event,
        xfixes::{self, ConnectionExt as _, SelectionEventMask},
        xproto::*,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

pub struct Clipboard<'a> {
    c: &'a RustConnection,
    window: Window,
    clipboard: Atom,
    targets: Atom,
    utf8: Atom,
    text_target: Atom,
    property: Atom,
    owned: Option<String>,
}

impl<'a> Clipboard<'a> {
    /// None when the server lacks XFIXES, so the capability is not offered.
    pub fn new(c: &'a RustConnection, root: Window) -> Result<Option<Self>> {
        if c.extension_information(xfixes::X11_EXTENSION_NAME)?
            .is_none()
        {
            return Ok(None);
        }
        c.xfixes_query_version(1, 0)?.reply()?;
        let atom = |name: &[u8]| -> Result<Atom> { Ok(c.intern_atom(false, name)?.reply()?.atom) };
        let window = c.generate_id()?;
        c.create_window(
            0,
            window,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().override_redirect(1),
        )?
        .check()?;
        let clipboard = Self {
            c,
            window,
            clipboard: atom(b"CLIPBOARD")?,
            targets: atom(b"TARGETS")?,
            utf8: atom(b"UTF8_STRING")?,
            text_target: atom(b"TEXT")?,
            property: atom(b"X11_BRIDGE_CLIPBOARD")?,
            owned: None,
        };
        c.xfixes_select_selection_input(
            window,
            clipboard.clipboard,
            SelectionEventMask::SET_SELECTION_OWNER,
        )?
        .check()?;
        Ok(Some(clipboard))
    }

    /// Take CLIPBOARD ownership so X11 clients paste `text`.
    pub fn set(&mut self, text: String) -> Result<()> {
        self.owned = Some(text);
        self.c
            .set_selection_owner(self.window, self.clipboard, CURRENT_TIME)?
            .check()?;
        if self.c.get_selection_owner(self.clipboard)?.reply()?.owner != self.window {
            self.owned = None;
        }
        Ok(())
    }

    /// Ask the current owner for its text; the answer arrives through `handle`.
    pub fn request(&self, time: Timestamp) -> Result<()> {
        let owner = self.c.get_selection_owner(self.clipboard)?.reply()?.owner;
        if owner != NONE && owner != self.window {
            self.c.convert_selection(
                self.window,
                self.clipboard,
                self.utf8,
                self.property,
                time,
            )?;
        }
        Ok(())
    }

    /// Returns text another X11 client put on the clipboard.
    pub fn handle(&mut self, event: &Event) -> Result<Option<String>> {
        match event {
            Event::XfixesSelectionNotify(e) if e.selection == self.clipboard => {
                if e.owner != self.window {
                    self.owned = None;
                    self.request(e.selection_timestamp)?;
                }
            }
            Event::SelectionNotify(e)
                if e.requestor == self.window
                    && e.selection == self.clipboard
                    && e.property != NONE =>
            {
                let reply = self
                    .c
                    .get_property(
                        true,
                        self.window,
                        self.property,
                        AtomEnum::ANY,
                        0,
                        (MAX_CLIPBOARD / 4 + 1) as u32,
                    )?
                    .reply()?;
                // shortcut: INCR transfers and non-UTF-8 targets are skipped; add INCR if large copies matter.
                if reply.type_ == self.utf8
                    && reply.bytes_after == 0
                    && reply.value.len() <= MAX_CLIPBOARD
                {
                    return Ok(String::from_utf8(reply.value).ok());
                }
            }
            Event::SelectionRequest(e)
                if e.owner == self.window && e.selection == self.clipboard =>
            {
                self.answer(e)?;
            }
            Event::SelectionClear(e) if e.owner == self.window && e.selection == self.clipboard => {
                self.owned = None;
            }
            _ => {}
        }
        Ok(None)
    }

    fn answer(&self, e: &SelectionRequestEvent) -> Result<()> {
        // Obsolete requestors pass no property and expect the target name.
        let property = if e.property == NONE {
            e.target
        } else {
            e.property
        };
        // A requestor can vanish mid-transfer; its errors must not end the stream.
        let stored = match &self.owned {
            Some(_) if e.target == self.targets => self
                .c
                .change_property32(
                    PropMode::REPLACE,
                    e.requestor,
                    property,
                    AtomEnum::ATOM,
                    &[self.targets, self.utf8, self.text_target],
                )?
                .check()
                .is_ok(),
            // shortcut: no INCR, so text must fit one request; add INCR if large copies matter.
            Some(text)
                if (e.target == self.utf8 || e.target == self.text_target)
                    && text.len() + 64 <= self.c.maximum_request_bytes() =>
            {
                self.c
                    .change_property8(
                        PropMode::REPLACE,
                        e.requestor,
                        property,
                        self.utf8,
                        text.as_bytes(),
                    )?
                    .check()
                    .is_ok()
            }
            _ => false,
        };
        let _ = self
            .c
            .send_event(
                false,
                e.requestor,
                EventMask::NO_EVENT,
                SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: e.time,
                    requestor: e.requestor,
                    selection: e.selection,
                    target: e.target,
                    property: if stored { property } else { NONE },
                },
            )?
            .check();
        Ok(())
    }
}

impl Drop for Clipboard<'_> {
    fn drop(&mut self) {
        let _ = self.c.destroy_window(self.window);
        let _ = self.c.flush();
    }
}
