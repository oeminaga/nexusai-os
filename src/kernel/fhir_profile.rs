//! NexusAI DeviceDefinition profile and its validator (pure leaf, 2026-12-12).
//!
//! The on-device FHIR endpoint used to serve a DeviceDefinition that claimed
//! no profile, and offered no way to check a resource.  This leaf holds the
//! project's OWN profile (the StructureDefinition is data in
//! `assets/fhir/`, served verbatim) and the checker behind
//! `POST /fhir/DeviceDefinition/$validate`.
//!
//! What the checker is, so nobody overclaims it:
//!   - It checks the elements the profile constrains (cardinality, type,
//!     value rules) and the JSON shape of the data types those elements use.
//!   - Top-level elements outside the profile are checked by NAME only
//!     against the R4 DeviceDefinition element list; their content is not
//!     examined.
//!   - It is not a general FHIR validator: no terminology lookups, no
//!     invariants from the base specification, no other resource type, no
//!     other profile.
//!   - The profile derives from no implementation guide and no external
//!     validator has been run against it or against this code.
//!
//! Input is untrusted (any mTLS client with the read scope may post): the
//! JSON parser is depth-capped (`json_lite::MAX_DEPTH`), the issue list is
//! capped (`MAX_ISSUES`), and every issue text is a fixed string - nothing
//! from the posted body is ever echoed back, logged or audited.
//!
//! The rules here and the differential in the asset are two statements of
//! the same profile; `fhir_profile_tests` in `tests/kernel_unit_tests.rs`
//! holds them together (every required path of the asset is enforced, and
//! the resource the device serves about itself passes).

extern crate alloc;
use crate::kernel::json_lite::{self, Value};
use alloc::string::String;
use alloc::vec::Vec;

/// Canonical identifier of the profile.  A URN, not a URL: the project owns
/// no domain to host a resolvable canonical under, and a URL on somebody
/// else's domain would be a false statement.  Must equal `url` in the asset.
pub const PROFILE_URL: &str = "urn:nexusai:fhir:StructureDefinition:nexusai-device-definition";
/// Logical id of the StructureDefinition (the last path segment it is read at).
pub const PROFILE_ID: &str = "nexusai-device-definition";
/// The StructureDefinition, served verbatim by the FHIR endpoint.
pub const PROFILE_JSON: &str =
    include_str!("../../assets/fhir/nexusai-device-definition.profile.json");

/// At most this many issues are reported for one resource; a resource with
/// more problems than this is simply "invalid", and the cap bounds the
/// response an untrusted client can make the device build.
pub const MAX_ISSUES: usize = 16;

/// FHIR `IssueType` codes this checker reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueCode {
    /// The body is not the JSON the operation takes.
    Invalid,
    /// An element is missing, misplaced, of the wrong JSON type or unknown.
    Structure,
    /// A required element is absent.
    Required,
    /// An element is present but its value breaks a rule.
    Value,
    /// A code is outside a required value set.
    CodeInvalid,
    /// The request asks for something this endpoint does not do.
    NotSupported,
}

impl IssueCode {
    pub fn as_str(self) -> &'static str {
        match self {
            IssueCode::Invalid => "invalid",
            IssueCode::Structure => "structure",
            IssueCode::Required => "required",
            IssueCode::Value => "value",
            IssueCode::CodeInvalid => "code-invalid",
            IssueCode::NotSupported => "not-supported",
        }
    }
}

/// One finding.  `expression` and `text` are fixed strings by construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Issue {
    pub code: IssueCode,
    /// FHIRPath-style location, without indices (e.g. `DeviceDefinition.type.coding`).
    pub expression: &'static str,
    pub text: &'static str,
}

/// Outcome of one `$validate` call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The body could not be taken as input at all (not UTF-8, not JSON, not
    /// an object, or a request this endpoint does not serve).  HTTP 400.
    Rejected(Issue),
    /// Validation ran.  An empty list means the resource conforms.  HTTP 200
    /// either way, as the `$validate` operation defines.
    Checked(Vec<Issue>),
}

/// Top-level elements of the R4 (4.0.1) DeviceDefinition, plus the elements
/// every resource carries.  Anything else is reported as unknown.
const KNOWN_ELEMENTS: &[&str] = &[
    "resourceType",
    "id",
    "meta",
    "implicitRules",
    "language",
    "text",
    "contained",
    "extension",
    "modifierExtension",
    "identifier",
    "udiDeviceIdentifier",
    "manufacturerString",
    "manufacturerReference",
    "deviceName",
    "modelNumber",
    "type",
    "specialization",
    "version",
    "safety",
    "shelfLifeStorage",
    "physicalCharacteristics",
    "languageCode",
    "capability",
    "property",
    "owner",
    "contact",
    "url",
    "onlineInformation",
    "note",
    "quantity",
    "parentDevice",
    "material",
];

/// `DeviceNameType`, a REQUIRED binding in R4.
const DEVICE_NAME_TYPES: &[&str] = &[
    "udi-label-name",
    "user-friendly-name",
    "patient-reported-name",
    "manufacturer-name",
    "model-name",
    "other",
];

struct Report {
    issues: Vec<Issue>,
}

impl Report {
    fn add(&mut self, code: IssueCode, expression: &'static str, text: &'static str) {
        if self.issues.len() < MAX_ISSUES {
            self.issues.push(Issue {
                code,
                expression,
                text,
            });
        }
    }
}

/// Validate the body of `POST /fhir/DeviceDefinition/$validate`.
///
/// The body is either a DeviceDefinition, or a `Parameters` resource whose
/// `resource` parameter holds one (both forms are in the operation's
/// definition).  A `profile` parameter is accepted only when it names this
/// profile; `mode` is ignored (the endpoint stores nothing, so every mode
/// means "is this resource valid").
pub fn validate(body: &[u8]) -> Outcome {
    let Ok(text) = core::str::from_utf8(body) else {
        return rejected(IssueCode::Invalid, "", "The body is not UTF-8 text.");
    };
    let root = match json_lite::parse(text) {
        Ok(v) => v,
        Err(json_lite::JsonError::DepthExceeded) => {
            return rejected(IssueCode::Invalid, "", "The JSON is nested too deeply.");
        }
        Err(_) => return rejected(IssueCode::Invalid, "", "The body is not valid JSON."),
    };
    if root.as_obj().is_none() {
        return rejected(IssueCode::Invalid, "", "The body is not a JSON object.");
    }
    match root.get("resourceType").and_then(Value::as_str) {
        Some("DeviceDefinition") => Outcome::Checked(check_device_definition(&root)),
        Some("Parameters") => validate_parameters(&root),
        Some(_) => rejected(
            IssueCode::NotSupported,
            "",
            "Only a DeviceDefinition can be validated here.",
        ),
        None => rejected(
            IssueCode::Invalid,
            "",
            "The body has no resourceType, or it is not a string.",
        ),
    }
}

fn rejected(code: IssueCode, expression: &'static str, text: &'static str) -> Outcome {
    Outcome::Rejected(Issue {
        code,
        expression,
        text,
    })
}

fn validate_parameters(root: &Value) -> Outcome {
    let Some(params) = root.get("parameter").and_then(Value::as_arr) else {
        return rejected(
            IssueCode::Invalid,
            "Parameters.parameter",
            "The Parameters resource has no parameter list.",
        );
    };
    let mut resource: Option<&Value> = None;
    for p in params {
        match p.get("name").and_then(Value::as_str) {
            Some("resource") => {
                if resource.is_some() {
                    return rejected(
                        IssueCode::Invalid,
                        "Parameters.parameter",
                        "More than one resource parameter was sent.",
                    );
                }
                resource = p.get("resource");
            }
            Some("profile") => {
                // valueUri / valueCanonical / valueString: clients differ.
                let named = ["valueCanonical", "valueUri", "valueString"]
                    .iter()
                    .find_map(|k| p.get(k).and_then(Value::as_str));
                if named != Some(PROFILE_URL) {
                    return rejected(
                        IssueCode::NotSupported,
                        "Parameters.parameter",
                        "This endpoint validates against the NexusAI device definition profile only.",
                    );
                }
            }
            // `mode` and anything else: ignored, see the function comment.
            _ => {}
        }
    }
    match resource {
        Some(r) if r.get("resourceType").and_then(Value::as_str) == Some("DeviceDefinition") => {
            Outcome::Checked(check_device_definition(r))
        }
        Some(_) => rejected(
            IssueCode::NotSupported,
            "Parameters.parameter",
            "Only a DeviceDefinition can be validated here.",
        ),
        None => rejected(
            IssueCode::Invalid,
            "Parameters.parameter",
            "The Parameters resource has no resource parameter.",
        ),
    }
}

/// Check one DeviceDefinition object against the profile.  Empty = conforms.
pub fn check_device_definition(dd: &Value) -> Vec<Issue> {
    let mut r = Report { issues: Vec::new() };
    let Some(members) = dd.as_obj() else {
        r.add(
            IssueCode::Structure,
            "DeviceDefinition",
            "The resource is not a JSON object.",
        );
        return r.issues;
    };

    // Names: no element twice, none outside R4.  `_name` siblings carry the
    // id/extensions of a primitive and are legal next to a known element.
    for (i, (name, _)) in members.iter().enumerate() {
        if members[..i].iter().any(|(earlier, _)| earlier == name) {
            r.add(
                IssueCode::Structure,
                "DeviceDefinition",
                "An element appears more than once.",
            );
        }
        let base = name.strip_prefix('_').unwrap_or(name);
        if !KNOWN_ELEMENTS.contains(&base) {
            r.add(
                IssueCode::Structure,
                "DeviceDefinition",
                "An element is not part of the FHIR R4 DeviceDefinition.",
            );
        }
    }

    check_id(dd, &mut r);
    check_meta(dd, &mut r);
    check_manufacturer(dd, &mut r);
    required_string(
        dd,
        "modelNumber",
        "DeviceDefinition.modelNumber",
        "The model number is required.",
        "The model number must be a non-empty string.",
        &mut r,
    );
    check_version(dd, &mut r);
    check_device_name(dd, &mut r);
    check_type(dd, &mut r);
    check_safety(dd, &mut r);
    r.issues
}

/// FHIR `string`: at least one character that is not whitespace, and no
/// leading or trailing whitespace is fine but an all-blank value is not.
fn is_fhir_string(s: &str) -> bool {
    !s.trim().is_empty()
}

/// FHIR `id`: `[A-Za-z0-9\-\.]{1,64}`.
fn is_fhir_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
}

/// FHIR `code`: no leading or trailing whitespace, no double spaces inside.
fn is_fhir_code(s: &str) -> bool {
    !s.is_empty() && s.trim() == s && !s.contains("  ") && !s.contains(['\t', '\n', '\r'])
}

/// FHIR `uri` in a Coding.system: must be absolute, so it has a scheme.
fn is_absolute_uri(s: &str) -> bool {
    match s.split_once(':') {
        Some((scheme, rest)) => {
            !rest.is_empty()
                && scheme
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_alphabetic())
                && scheme
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-' || b == b'.')
                && !s.contains(char::is_whitespace)
        }
        None => false,
    }
}

fn check_id(dd: &Value, r: &mut Report) {
    match dd.get("id") {
        None => r.add(
            IssueCode::Required,
            "DeviceDefinition.id",
            "The id is required.",
        ),
        Some(Value::Str(s)) if is_fhir_id(s) => {}
        Some(_) => r.add(
            IssueCode::Value,
            "DeviceDefinition.id",
            "The id must be 1 to 64 characters from A-Z, a-z, 0-9, '-' and '.'.",
        ),
    }
}

fn check_meta(dd: &Value, r: &mut Report) {
    let Some(meta) = dd.get("meta") else { return };
    if meta.as_obj().is_none() {
        r.add(
            IssueCode::Structure,
            "DeviceDefinition.meta",
            "meta must be an object.",
        );
        return;
    }
    if let Some(profile) = meta.get("profile") {
        let ok = profile.as_arr().is_some_and(|a| {
            !a.is_empty() && a.iter().all(|v| v.as_str().is_some_and(is_fhir_string))
        });
        if !ok {
            r.add(
                IssueCode::Structure,
                "DeviceDefinition.meta.profile",
                "meta.profile must be a non-empty list of canonical strings.",
            );
        }
    }
}

fn check_manufacturer(dd: &Value, r: &mut Report) {
    if dd.get("manufacturerReference").is_some() {
        r.add(
            IssueCode::Structure,
            "DeviceDefinition.manufacturer",
            "The profile allows the manufacturer as text only, not as a reference.",
        );
    }
    required_string(
        dd,
        "manufacturerString",
        "DeviceDefinition.manufacturer",
        "The manufacturer is required (manufacturerString).",
        "manufacturerString must be a non-empty string.",
        r,
    );
}

fn required_string(
    obj: &Value,
    key: &str,
    expression: &'static str,
    missing: &'static str,
    bad: &'static str,
    r: &mut Report,
) {
    match obj.get(key) {
        None => r.add(IssueCode::Required, expression, missing),
        Some(Value::Str(s)) if is_fhir_string(s) => {}
        Some(_) => r.add(IssueCode::Value, expression, bad),
    }
}

/// R4 `DeviceDefinition.version` is `0..* string` (it became a backbone
/// element with `.value` only in R5); the profile asks for at least one.
fn check_version(dd: &Value, r: &mut Report) {
    match dd.get("version") {
        None => r.add(
            IssueCode::Required,
            "DeviceDefinition.version",
            "At least one version is required.",
        ),
        Some(Value::Arr(items)) if !items.is_empty() => {
            if !items.iter().all(|v| v.as_str().is_some_and(is_fhir_string)) {
                r.add(
                    IssueCode::Value,
                    "DeviceDefinition.version",
                    "Each version must be a non-empty string (FHIR R4).",
                );
            }
        }
        Some(_) => r.add(
            IssueCode::Structure,
            "DeviceDefinition.version",
            "version must be a non-empty list of strings.",
        ),
    }
}

fn check_device_name(dd: &Value, r: &mut Report) {
    let items = match dd.get("deviceName") {
        None => {
            r.add(
                IssueCode::Required,
                "DeviceDefinition.deviceName",
                "At least one device name is required.",
            );
            return;
        }
        Some(Value::Arr(items)) if !items.is_empty() => items,
        Some(_) => {
            r.add(
                IssueCode::Structure,
                "DeviceDefinition.deviceName",
                "deviceName must be a non-empty list.",
            );
            return;
        }
    };
    for item in items {
        if !only_keys(
            item,
            &["id", "extension", "modifierExtension", "name", "type"],
        ) {
            r.add(
                IssueCode::Structure,
                "DeviceDefinition.deviceName",
                "A device name entry must be an object with name and type only.",
            );
            continue;
        }
        required_string(
            item,
            "name",
            "DeviceDefinition.deviceName.name",
            "A device name entry has no name.",
            "A device name must be a non-empty string.",
            r,
        );
        match item.get("type") {
            None => r.add(
                IssueCode::Required,
                "DeviceDefinition.deviceName.type",
                "A device name entry has no type.",
            ),
            Some(Value::Str(s)) if DEVICE_NAME_TYPES.contains(&s.as_str()) => {}
            Some(_) => r.add(
                IssueCode::CodeInvalid,
                "DeviceDefinition.deviceName.type",
                "The device name type is not one of the DeviceNameType codes.",
            ),
        }
    }
}

/// True when `v` is an object whose member names are all in `allowed`
/// (a leading `_` marks the extension sibling of a primitive).
fn only_keys(v: &Value, allowed: &[&str]) -> bool {
    v.as_obj().is_some_and(|members| {
        members
            .iter()
            .all(|(k, _)| allowed.contains(&k.strip_prefix('_').unwrap_or(k)))
    })
}

fn check_type(dd: &Value, r: &mut Report) {
    let Some(ty) = dd.get("type") else {
        r.add(
            IssueCode::Required,
            "DeviceDefinition.type",
            "The device type is required.",
        );
        return;
    };
    if !check_codeable_concept(
        ty,
        "DeviceDefinition.type",
        "DeviceDefinition.type.coding",
        r,
    ) {
        return;
    }
    // The profile's own rule on top of the data type: one coding at least,
    // each with a system and a code, so a reader can always look it up.
    let codings = ty.get("coding").and_then(Value::as_arr).unwrap_or(&[]);
    if codings.is_empty() {
        r.add(
            IssueCode::Required,
            "DeviceDefinition.type.coding",
            "The device type needs at least one coding.",
        );
    }
    for c in codings {
        if c.get("system").is_none() {
            r.add(
                IssueCode::Required,
                "DeviceDefinition.type.coding.system",
                "A device type coding has no system.",
            );
        }
        if c.get("code").is_none() {
            r.add(
                IssueCode::Required,
                "DeviceDefinition.type.coding.code",
                "A device type coding has no code.",
            );
        }
    }
}

fn check_safety(dd: &Value, r: &mut Report) {
    let Some(safety) = dd.get("safety") else {
        return;
    };
    let Some(items) = safety.as_arr().filter(|a| !a.is_empty()) else {
        r.add(
            IssueCode::Structure,
            "DeviceDefinition.safety",
            "safety must be a non-empty list.",
        );
        return;
    };
    for item in items {
        check_codeable_concept(
            item,
            "DeviceDefinition.safety",
            "DeviceDefinition.safety.coding",
            r,
        );
    }
}

/// JSON shape of a CodeableConcept and its Codings.  Returns false when the
/// value is not usable as one at all (the caller then skips its own rules).
fn check_codeable_concept(
    v: &Value,
    expression: &'static str,
    coding_expression: &'static str,
    r: &mut Report,
) -> bool {
    if !only_keys(v, &["id", "extension", "coding", "text"]) {
        r.add(
            IssueCode::Structure,
            expression,
            "A codeable concept must be an object with coding and text only.",
        );
        return false;
    }
    if let Some(text) = v.get("text") {
        if !text.as_str().is_some_and(is_fhir_string) {
            r.add(
                IssueCode::Value,
                expression,
                "The text of a codeable concept must be a non-empty string.",
            );
        }
    }
    let Some(coding) = v.get("coding") else {
        return true;
    };
    let Some(codings) = coding.as_arr().filter(|a| !a.is_empty()) else {
        r.add(
            IssueCode::Structure,
            coding_expression,
            "coding must be a non-empty list.",
        );
        return false;
    };
    for c in codings {
        if !only_keys(
            c,
            &[
                "id",
                "extension",
                "system",
                "version",
                "code",
                "display",
                "userSelected",
            ],
        ) {
            r.add(
                IssueCode::Structure,
                coding_expression,
                "A coding must be an object with system, version, code, display and userSelected only.",
            );
            continue;
        }
        if let Some(system) = c.get("system") {
            if !system.as_str().is_some_and(is_absolute_uri) {
                r.add(
                    IssueCode::Value,
                    coding_expression,
                    "A coding system must be an absolute URI.",
                );
            }
        }
        if let Some(code) = c.get("code") {
            if !code.as_str().is_some_and(is_fhir_code) {
                r.add(
                    IssueCode::Value,
                    coding_expression,
                    "A code must be a non-empty string without surrounding whitespace.",
                );
            }
        }
        for key in ["display", "version"] {
            if let Some(val) = c.get(key) {
                if !val.as_str().is_some_and(is_fhir_string) {
                    r.add(
                        IssueCode::Value,
                        coding_expression,
                        "The display and version of a coding must be non-empty strings.",
                    );
                }
            }
        }
        if let Some(sel) = c.get("userSelected") {
            if sel.as_bool().is_none() {
                r.add(
                    IssueCode::Value,
                    coding_expression,
                    "userSelected must be true or false.",
                );
            }
        }
    }
    true
}

/// Required element paths the asset's differential states (`min >= 1`), as
/// the host test reads them, so a rule added to the data without a check in
/// this file fails the build's tests rather than shipping unenforced.
pub fn asset_required_paths() -> Vec<String> {
    let mut out = Vec::new();
    let Ok(root) = json_lite::parse(PROFILE_JSON) else {
        return out;
    };
    let elements = root
        .get("differential")
        .and_then(|d| d.get("element"))
        .and_then(Value::as_arr)
        .unwrap_or(&[]);
    for e in elements {
        let min_one = matches!(e.get("min"), Some(Value::Num(n)) if *n >= 1.0);
        if let (true, Some(path)) = (min_one, e.get("path").and_then(Value::as_str)) {
            out.push(String::from(path));
        }
    }
    out
}
