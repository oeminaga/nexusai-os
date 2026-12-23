# US Core gap closure: design (2026-12-22)

Owner request: "add provenance records and add missing data and US Core
server claim".  Source notes: `research_notes/US Core gap closure options/`
(local, not committed).

## Goal

The FHIR listener answers with everything US Core 6.1.0 asks for that a
sender can state in HL7 v2, says where each record came from, and declares
`instantiates` us-core-server.

Not in scope: SMART App Launch (options in the local report), profiles for
data the device does not receive, writing over FHIR.

## Rules

1. Nothing is invented.  What the sender leaves out, or sends in a form the
   device does not understand, is absent from the resource.
2. A new HL7 field is read leniently: a value over its cap is "not sent",
   never a reason to refuse a message that was taken before.
3. RAM only, bounded, zeroed on drop, behind the same scope and the same
   operator switch (AC-015, R-041) as before.

## Data

| FHIR | HL7 v2 |
|---|---|
| Patient address, telecom | PID-11, PID-13/14 |
| Patient race, ethnicity | PID-10, PID-22, CDC/OMB codes only (plus H/N) |
| Patient language, deceased | PID-15 (fixed table), PID-29/30 |
| Patient suffix, maiden name | PID-5.4; PID-5 repetition of type M |
| Encounter participant | PV1-7/8/9/17; ROL-3/4/5/6 adds the period |
| Encounter reason, discharge | PV2-3; PV1-36, PV1-45 |
| Location | PV1-3 |
| ServiceRequest requester | ORC-12 with ORC-14/24, else OBR-16 |
| ServiceRequest period, reason | TQ1-7/8, ORC-7.4/.5, OBR-27.4/.5; OBR-31 |
| Specimen | SPM-2/4/8/17/24, else OBR-15 |
| Organization | MSH-4 |
| Provenance recorded | MSH-7 with seconds and zone, else the time the device received it |

Not mapped, because no HL7 v2 field states it: tribal affiliation, the
us-core-sex extension (PID-8 is administrative sex), contact details of the
sending organization and of a location.

A discharge (A03) used to erase the stay, so a disposition could never be
served.  The store now keeps the last 32 discharged stays; A13 and a new
admit under the same visit number take the stay out of that list.

## Provenance

One Provenance per Patient, Encounter, ServiceRequest and received
Observation, id `v-<id of the target>`, built on request from the sender
facts stored with the row.  Transmitter = the Organization of MSH-4; author
= the ordering provider on behalf of that organization for an order with a
usable ORC-12, else the organization.  A stay put together from
messages of several facilities names each of them as an author.  A
requester known only from OBR-16 is not an author.  No MSH-4, or no usable time: no
Provenance.  11073 measurements have none (no HL7 sender).

## Page size

The HTTPS server sends one response as one TLS record out of a 16 KiB
buffer and closes the connection when it does not fit.  A search page
therefore also ends at a byte budget and carries a `next` link.

## The claim

`CapabilityStatement.instantiates` names us-core-server only in a build that
registered the patient-data routes.  US Core 6.1.0 contradicts itself on
SMART App Launch: the security page says SHALL, the server
CapabilityStatement says SHOULD.  The claim follows the CapabilityStatement
it names; `rest.documentation` says that access is by mutual TLS and that
SMART App Launch is not offered.  It is a self-declaration, not a
certification.
