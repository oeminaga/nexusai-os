//! When a device may restart with nobody there.
//!
//! This is a rule about what the device can observe.  It is NOT a proof that
//! no patient depends on the device; no text may say so.

/// What is going on, one fact per field: `Some(true)` = in use,
/// `Some(false)` = not, `None` = could not be read, which counts as in use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InUse {
    /// An app, a window, a command or a half-typed line instead of the bare
    /// console prompt.
    pub foreground: Option<bool>,
    /// A key, pointer or touch in the last [`QUIET_INPUT_S`] seconds.
    pub input: Option<bool>,
    /// A patient screen, video, or a "do not interrupt" hold.
    pub screen: Option<bool>,
    pub recording: Option<bool>,
    pub usb_share: Option<bool>,
    /// An HL7, DICOM, 11073 or FHIR client now or in the last
    /// [`QUIET_CLIENT_S`] seconds.
    pub medical_client: Option<bool>,
    /// A connected sensor or a live safety display.
    pub sensor: Option<bool>,
    /// An unconfirmed send to an EHR or an open records session.
    pub records: Option<bool>,
    pub update: Option<bool>,
    pub model: Option<bool>,
    /// This device holds the outputs of a redundancy group.
    pub group_output: Option<bool>,
}

pub const QUIET_INPUT_S: u64 = 600;
pub const QUIET_CLIENT_S: u64 = 900;

/// May the device restart without a person?
///
/// # Errors
/// The first reason not to, for the console and report.
pub fn clearly_idle(now: &InUse) -> Result<(), &'static str> {
    // Destructured so that a new fact cannot be forgotten here.
    let InUse {
        foreground,
        input,
        screen,
        recording,
        usb_share,
        medical_client,
        sensor,
        records,
        update,
        model,
        group_output,
    } = *now;
    for (fact, reason) in [
        (foreground, "app-open"),
        (input, "recent-input"),
        (screen, "screen-in-use"),
        (recording, "recording"),
        (usb_share, "usb-share"),
        (medical_client, "medical-client"),
        (sensor, "sensor"),
        (records, "records"),
        (update, "update"),
        (model, "model"),
        (group_output, "group-output"),
    ] {
        if fact != Some(false) {
            return Err(reason);
        }
    }
    Ok(())
}
