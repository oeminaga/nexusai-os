//! Routes for patient data over FHIR (2026-12-12).  Glue over the pure
//! leaf `fhir_uscore`: this file owns the scope, the stores' locks and the
//! audit row; it builds no resource and decides no match.
//!
//! WHO MAY READ.  A verified mTLS client certificate holding
//! `fhir::SCOPE_FHIR_PATIENT_READ` - a bit of its own, so no certificate
//! issued before 2026-12-12 has it and the routes answer 403 to every
//! client until an operator (or the trust bundle) grants it.  The HTTPS
//! server checks certificate, session binding and scope BEFORE a handler
//! here runs (`https::register_route_scoped`).  This is the first remote
//! reader of what the HL7 and 11073 listeners keep; until now those records
//! left the device only through a signed-in clinician's local console.
//!
//! THE OPERATOR SWITCH (same day, owner decision).  The scope is not
//! enough by itself: `medstream enable fhir` - Admin sign-in, local
//! console, OFF on every device until then - decides whether kept records
//! leave the device by this door at all (`med_chan_svc::fhir_read_enabled`,
//! UCF AC-015).  Off = 403 with a fixed text and a Denied audit row; the
//! refusal says nothing about what the stores hold.  `$validate` is not
//! behind the switch: it reads no kept record, it judges the posted body
//! and drops it.
//!
//! THE HOSPITAL'S TOKENS (2026-12-23, feature `smart-on-fhir`, off by
//! default).  With `medstream enable smart` a client the installed settings
//! file names must also present an access token from the hospital's server,
//! and the token's scopes must cover every type the request would return.
//! `smart_rs_svc::admit` decides before a store is read, so a refusal is the
//! same for a patient who is here and one who is not.
//!
//! WHAT IS RECORDED.  One `MED_STREAM` audit row per answered request:
//! which resource type and how many resources left the device.  Never an
//! identifier, a search value or the path's query string (a query string
//! carries MRNs).  The structured log gets the type path only, for the
//! same reason.
//!
//! The stores are RAM-only and bounded (`hl7_store`, `ieee11073_obs`), so
//! a search walks at most a few hundred rows; there is no index and none
//! is needed.

extern crate alloc;
use alloc::string::String;
use alloc::vec::Vec;

use super::audit::{audit_log, AuditAction, AuditResult};
use super::fhir::{self, SCOPE_FHIR_PATIENT_READ};
use super::fhir_uscore::{self as core_, DeviceObs, Reply, Rt, Status};
use super::{https, logging, metrics, mllpd};

fn audit_resource(rt: Rt) -> &'static str {
    match rt {
        Rt::Patient => "fhir/patient-data/Patient",
        Rt::Encounter => "fhir/patient-data/Encounter",
        Rt::Observation => "fhir/patient-data/Observation",
        Rt::ServiceRequest => "fhir/patient-data/ServiceRequest",
        Rt::Practitioner => "fhir/patient-data/Practitioner",
        Rt::Organization => "fhir/patient-data/Organization",
        Rt::Location => "fhir/patient-data/Location",
        Rt::Specimen => "fhir/patient-data/Specimen",
        Rt::Provenance => "fhir/patient-data/Provenance",
    }
}

fn type_path(rt: Rt) -> &'static str {
    match rt {
        Rt::Patient => "/fhir/Patient",
        Rt::Encounter => "/fhir/Encounter",
        Rt::Observation => "/fhir/Observation",
        Rt::ServiceRequest => "/fhir/ServiceRequest",
        Rt::Practitioner => "/fhir/Practitioner",
        Rt::Organization => "/fhir/Organization",
        Rt::Location => "/fhir/Location",
        Rt::Specimen => "/fhir/Specimen",
        Rt::Provenance => "/fhir/Provenance",
    }
}

fn respond(status: https::HttpStatus, body: Vec<u8>) -> https::HttpResponse {
    https::HttpResponse::new(status)
        .with_header("Content-Type", String::from("application/fhir+json"))
        // Patient data: no intermediary or client cache may keep it.
        .with_header("Cache-Control", String::from("no-store"))
        .with_body(body)
}

/// The 11073 measurements as the leaf takes them (newest first per agent).
#[cfg(feature = "ieee-11073")]
fn device_observations() -> Vec<DeviceObs> {
    use super::ieee11073_obs as obs;
    use core::fmt::Write;
    super::ieee11073d::with_measurements(|store, _now| {
        let mut out = Vec::new();
        for a in store.agents() {
            let agent = core_::fnv64(&[&a.peer, &a.sys_id]);
            for (i, rec) in a.recent().enumerate() {
                let o = &rec.obs;
                let mut value = String::new();
                let _ = obs::fmt_value(o.value, &mut value);
                let date = o.time.map(|t| {
                    let mut d = String::new();
                    let _ = write!(d, "{:04}-{:02}-{:02}", t.year, t.month, t.day);
                    d
                });
                let back = u32::try_from(i).unwrap_or(u32::MAX).saturating_add(1);
                out.push(DeviceObs {
                    agent,
                    // The newest record is observation `total - 1`.
                    number: a.total.wrapping_sub(back),
                    code: o.code,
                    code_name: obs::code_name(o.code),
                    unit: o.unit,
                    unit_name: obs::unit_name(o.unit),
                    value,
                    date,
                });
            }
        }
        out
    })
}

#[cfg(not(feature = "ieee-11073"))]
fn device_observations() -> Vec<DeviceObs> {
    Vec::new()
}

/// A script's own read of the same resources (`fhir.kept`, 2026-12-23): no
/// network, so neither the certificate scope nor the remote-read switch
/// applies; the kept-record gate does.  Each source counts only while its
/// own `medstream` switch is on.  `Err` = errno.
#[cfg(feature = "medical-remote")]
pub fn for_script(target: &[u8]) -> Result<Reply, i32> {
    use super::med_chan_svc::{self as svc, Kind};
    svc::kept_read_allowed(Kind::Fhir)?;
    let dev = if svc::enabled(Kind::Ieee11073) {
        device_observations()
    } else {
        Vec::new()
    };
    let base = core_::base_url(None);
    let reply = if svc::enabled(Kind::Mllp) {
        mllpd::with_records(|store| core_::answer(target, &base, store, &dev)).ok_or(svc::EAGAIN)?
    } else {
        core_::answer(target, &base, &super::hl7_store::Store::new(), &dev)
    };
    svc::kept_read_audit(Kind::Fhir, reply.resources);
    Ok(reply)
}

/// `POST <type>/_search`: the search parameters travel in the body, so a
/// proxy in between never logs them.  The same search, the same gates.
fn post_search(rt: Rt, req: &https::HttpRequest) -> https::HttpResponse {
    let form = req.headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case(b"content-type")
            && v.to_ascii_lowercase()
                .starts_with(b"application/x-www-form-urlencoded")
    });
    // An empty body needs no type; anything else must say it is a form, or
    // parameters could be dropped and the search silently widened.
    match core_::posted_search(req.path, req.body) {
        Some(target) if form || req.body.is_empty() => answer(rt, req, &target),
        Some(_) => respond(
            https::HttpStatus::BadRequest,
            core_::outcome(
                "error",
                "invalid",
                "A posted search takes application/x-www-form-urlencoded.",
            ),
        ),
        None => respond(
            https::HttpStatus::NotFound,
            core_::outcome("error", "not-found", "No such resource."),
        ),
    }
}

fn get(rt: Rt, req: &https::HttpRequest) -> https::HttpResponse {
    answer(rt, req, req.path)
}

/// The reply to a request `smart_rs_svc::admit` refused.  One text per
/// status: it never says which check failed (the audit row does).
#[cfg(feature = "smart-on-fhir")]
fn smart_refusal(reason: super::smart_rs::Reason) -> https::HttpResponse {
    let (status, code, text) = match reason.status() {
        403 => (
            https::HttpStatus::Forbidden,
            "forbidden",
            "This client may not read this.",
        ),
        503 => (
            https::HttpStatus::ServiceUnavailable,
            "transient",
            "Access tokens cannot be checked on this device now.",
        ),
        _ => (
            https::HttpStatus::Unauthorized,
            "login",
            "A valid access token is required.",
        ),
    };
    let r = respond(status, core_::outcome("error", code, text));
    match reason.challenge() {
        Some(c) => r.with_header("WWW-Authenticate", String::from(c)),
        None => r,
    }
}

/// `GET /fhir/.well-known/smart-configuration`: where the hospital's server
/// is.  Public by the SMART specification, read before a client has
/// anything to show; it holds addresses from the settings file and no
/// patient data.
#[cfg(feature = "smart-on-fhir")]
fn smart_configuration(_req: &https::HttpRequest) -> https::HttpResponse {
    match super::smart_rs_svc::discovery() {
        Some(body) => https::HttpResponse::new(https::HttpStatus::Ok)
            .with_header("Content-Type", String::from("application/json"))
            .with_body(body),
        None => respond(
            https::HttpStatus::NotFound,
            core_::outcome("error", "not-found", "No such resource."),
        ),
    }
}

fn answer(rt: Rt, req: &https::HttpRequest, target: &[u8]) -> https::HttpResponse {
    if !super::med_chan_svc::fhir_read_enabled() {
        // Before the stores are touched.  Denied, with the count 0: a
        // certificate with the scope asked and the operator has not opened
        // this door - a row someone reviewing access wants to see.
        logging::log_auth(
            metrics::uptime_ticks(),
            "fhir-server",
            "data-access",
            type_path(rt),
            logging::LogOutcome::Failure,
            "operator-switch-off",
        );
        audit_log(
            0,
            AuditAction::MedStream,
            audit_resource(rt),
            AuditResult::Denied,
            0,
        );
        return respond(
            https::HttpStatus::Forbidden,
            core_::outcome(
                "error",
                "forbidden",
                "Remote reads of patient data are switched off on this device.",
            ),
        );
    }
    #[cfg(feature = "smart-on-fhir")]
    {
        let needs: Option<Vec<(&'static str, bool)>> = core_::needs(target).map(|n| {
            n.into_iter()
                .map(|(t, search)| (t.name(), search))
                .collect()
        });
        if let Err(reason) = super::smart_rs_svc::admit(req, needs.as_deref(), type_path(rt)) {
            return smart_refusal(reason);
        }
    }
    // Observation is the only type the 11073 store feeds.
    let dev = if rt == Rt::Observation {
        device_observations()
    } else {
        Vec::new()
    };
    let host = req
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(b"host"))
        .map(|(_, v)| *v);
    let base = core_::base_url(host);
    let reply: Option<Reply> =
        mllpd::with_records(|store| core_::answer(target, &base, store, &dev));
    let Some(reply) = reply else {
        // The listener holds the store this instant.  Not an empty result:
        // "no results" would be a wrong answer about a patient.
        logging::log_auth(
            metrics::uptime_ticks(),
            "fhir-server",
            "data-access",
            type_path(rt),
            logging::LogOutcome::Failure,
            "store-busy",
        );
        return respond(
            https::HttpStatus::ServiceUnavailable,
            core_::outcome("error", "transient", "The records are in use; try again."),
        )
        .with_header("Retry-After", String::from("1"));
    };
    let (status, outcome, reason, result) = match reply.status {
        Status::Ok => (
            https::HttpStatus::Ok,
            logging::LogOutcome::Success,
            "mtls-scope-verified",
            AuditResult::Success,
        ),
        Status::BadRequest => (
            https::HttpStatus::BadRequest,
            logging::LogOutcome::Failure,
            "request-refused",
            AuditResult::Failure,
        ),
        Status::NotFound => (
            https::HttpStatus::NotFound,
            logging::LogOutcome::Failure,
            "not-found",
            AuditResult::Failure,
        ),
    };
    logging::log_auth(
        metrics::uptime_ticks(),
        "fhir-server",
        "data-access",
        type_path(rt),
        outcome,
        reason,
    );
    audit_log(
        0,
        AuditAction::MedStream,
        audit_resource(rt),
        result,
        u32::try_from(reply.resources).unwrap_or(u32::MAX),
    );
    respond(status, reply.body)
}

fn validate(rt: Rt, req: &https::HttpRequest) -> https::HttpResponse {
    let checked = core_::validate(rt, req.body);
    let (rejected, body) = core_::validation_outcome(&checked);
    let reason = match &checked {
        core_::Checked::Rejected(_) => "validate-rejected",
        core_::Checked::Issues(i) if i.is_empty() => "validate-conforms",
        core_::Checked::Issues(_) => "validate-issues",
    };
    // The verdict class only: the posted resource is judged and dropped.
    logging::log_auth(
        metrics::uptime_ticks(),
        "fhir-server",
        "validate",
        type_path(rt),
        if rejected {
            logging::LogOutcome::Failure
        } else {
            logging::LogOutcome::Success
        },
        reason,
    );
    respond(
        if rejected {
            https::HttpStatus::BadRequest
        } else {
            https::HttpStatus::Ok
        },
        body,
    )
}

// One pair of plain fns per type: a route handler is a `fn`, not a closure.
fn get_patient(r: &https::HttpRequest) -> https::HttpResponse {
    get(Rt::Patient, r)
}
fn get_encounter(r: &https::HttpRequest) -> https::HttpResponse {
    get(Rt::Encounter, r)
}
fn get_observation(r: &https::HttpRequest) -> https::HttpResponse {
    get(Rt::Observation, r)
}
fn get_service_request(r: &https::HttpRequest) -> https::HttpResponse {
    get(Rt::ServiceRequest, r)
}
fn search_patient(r: &https::HttpRequest) -> https::HttpResponse {
    post_search(Rt::Patient, r)
}
fn validate_patient(r: &https::HttpRequest) -> https::HttpResponse {
    validate(Rt::Patient, r)
}
fn search_encounter(r: &https::HttpRequest) -> https::HttpResponse {
    post_search(Rt::Encounter, r)
}
fn validate_encounter(r: &https::HttpRequest) -> https::HttpResponse {
    validate(Rt::Encounter, r)
}
fn search_observation(r: &https::HttpRequest) -> https::HttpResponse {
    post_search(Rt::Observation, r)
}
fn validate_observation(r: &https::HttpRequest) -> https::HttpResponse {
    validate(Rt::Observation, r)
}
fn search_service_request(r: &https::HttpRequest) -> https::HttpResponse {
    post_search(Rt::ServiceRequest, r)
}
fn validate_service_request(r: &https::HttpRequest) -> https::HttpResponse {
    validate(Rt::ServiceRequest, r)
}

fn get_practitioner(r: &https::HttpRequest) -> https::HttpResponse {
    get(Rt::Practitioner, r)
}
fn search_practitioner(r: &https::HttpRequest) -> https::HttpResponse {
    post_search(Rt::Practitioner, r)
}
fn get_organization(r: &https::HttpRequest) -> https::HttpResponse {
    get(Rt::Organization, r)
}
fn search_organization(r: &https::HttpRequest) -> https::HttpResponse {
    post_search(Rt::Organization, r)
}
fn get_location(r: &https::HttpRequest) -> https::HttpResponse {
    get(Rt::Location, r)
}
fn search_location(r: &https::HttpRequest) -> https::HttpResponse {
    post_search(Rt::Location, r)
}
fn get_specimen(r: &https::HttpRequest) -> https::HttpResponse {
    get(Rt::Specimen, r)
}
fn search_specimen(r: &https::HttpRequest) -> https::HttpResponse {
    post_search(Rt::Specimen, r)
}
fn get_provenance(r: &https::HttpRequest) -> https::HttpResponse {
    get(Rt::Provenance, r)
}
fn search_provenance(r: &https::HttpRequest) -> https::HttpResponse {
    post_search(Rt::Provenance, r)
}

/// Register the routes, then list the types in the CapabilityStatement
/// (only once the routes exist).
pub fn register() -> Result<(), &'static str> {
    let routes: [(
        &'static [u8],
        https::RouteHandler,
        &'static [u8],
        https::RouteHandler,
        &'static [u8],
        https::RouteHandler,
    ); 4] = [
        (
            b"/fhir/Patient",
            get_patient,
            b"/fhir/Patient/$validate",
            validate_patient,
            b"/fhir/Patient/_search",
            search_patient,
        ),
        (
            b"/fhir/Encounter",
            get_encounter,
            b"/fhir/Encounter/$validate",
            validate_encounter,
            b"/fhir/Encounter/_search",
            search_encounter,
        ),
        (
            b"/fhir/Observation",
            get_observation,
            b"/fhir/Observation/$validate",
            validate_observation,
            b"/fhir/Observation/_search",
            search_observation,
        ),
        (
            b"/fhir/ServiceRequest",
            get_service_request,
            b"/fhir/ServiceRequest/$validate",
            validate_service_request,
            b"/fhir/ServiceRequest/_search",
            search_service_request,
        ),
    ];
    #[cfg(feature = "smart-on-fhir")]
    {
        static SOURCE: fhir::SmartSource = super::smart_rs_svc::oauth_addresses;
        fhir::set_smart_source(&SOURCE);
        https::register_route_scoped(
            b"GET",
            b"/fhir/.well-known/smart-configuration",
            smart_configuration,
            /*require_mtls=*/ false,
            0,
        )?;
    }
    for (path, get_fn, validate_path, validate_fn, search_path, search_fn) in routes {
        // `$validate` reads a posted resource and stores nothing, but its
        // verdict tells a caller what the device's patient resources look
        // like; it sits behind the same scope as the data.
        https::register_route_scoped(
            b"POST",
            validate_path,
            validate_fn,
            /*require_mtls=*/ true,
            SCOPE_FHIR_PATIENT_READ,
        )?;
        https::register_route_prefix_scoped(
            b"POST",
            search_path,
            search_fn,
            /*require_mtls=*/ true,
            SCOPE_FHIR_PATIENT_READ,
        )?;
        https::register_route_prefix_scoped(
            b"GET",
            path,
            get_fn,
            /*require_mtls=*/ true,
            SCOPE_FHIR_PATIENT_READ,
        )?;
    }
    // What the records above refer to (2026-12-22): no `$validate`.
    let named: [(
        &'static [u8],
        https::RouteHandler,
        &'static [u8],
        https::RouteHandler,
    ); 5] = [
        (
            b"/fhir/Practitioner",
            get_practitioner,
            b"/fhir/Practitioner/_search",
            search_practitioner,
        ),
        (
            b"/fhir/Organization",
            get_organization,
            b"/fhir/Organization/_search",
            search_organization,
        ),
        (
            b"/fhir/Location",
            get_location,
            b"/fhir/Location/_search",
            search_location,
        ),
        (
            b"/fhir/Specimen",
            get_specimen,
            b"/fhir/Specimen/_search",
            search_specimen,
        ),
        (
            b"/fhir/Provenance",
            get_provenance,
            b"/fhir/Provenance/_search",
            search_provenance,
        ),
    ];
    for (path, get_fn, search_path, search_fn) in named {
        https::register_route_prefix_scoped(
            b"POST",
            search_path,
            search_fn,
            /*require_mtls=*/ true,
            SCOPE_FHIR_PATIENT_READ,
        )?;
        https::register_route_prefix_scoped(
            b"GET",
            path,
            get_fn,
            /*require_mtls=*/ true,
            SCOPE_FHIR_PATIENT_READ,
        )?;
    }
    fhir::capability_add_resources(core_::capability_resources());
    Ok(())
}
