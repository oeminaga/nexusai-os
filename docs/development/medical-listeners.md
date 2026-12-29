# Medical listeners: how to use them

This guide shows how to try the four medical listeners of NexusAI OS and how
to use the same protocol code from Python on the device. It is the short
practical companion of the reference, [medical-protocols.md](../medical-protocols.md).

Status: every command and script below ran against the kernel in QEMU on
2026-12-12 (`make test-medical-e2e`, `make test-medstream`,
`make record-medical-listeners`). Nothing has run on a physical board,
against another vendor's system or against an interoperability test suite.
The listeners are not a conformance claim for any of the four standards.

## 1. What is there

| Listener | Port | Build feature | What it does |
|---|---|---|---|
| FHIR R4 over HTTPS | 8443 | `fhir-r4` | Read-only: capability statement, the device's own DeviceDefinition, the project's profile for it, a GraphQL endpoint, and `$validate` against that profile |
| HL7 v2 over MLLP | 2575 | `mllp` | Reads ADT (A01, A02, A03, A04, A06, A07, A08, A11, A12, A13), ORM^O01, OML^O21, OMG^O19, OMI^O23 and ORU^R01/R30/R31/R32, answers AA, AE or AR, keeps a bed census, orders and results in memory |
| DICOM SCP | 11112 | `dicom` | C-ECHO, C-STORE of 81 classes (CT, MR, ultrasound, X-ray and other images, reports, waveforms, radiotherapy) as Part 10 files, Study Root C-FIND and C-GET over the stored objects, Modality Worklist, exam reports (MPPS) shown next to the order |
| ISO/IEEE 11073-20601 manager | 11073 | `ieee-11073` | Association, configuration and event reports, release; keeps decoded measurements in memory |

The bundle `medical-device` enables all four. Every listener accepts only
TLS 1.3 with a trusted client certificate.

What they do not do: no FHIR create, update or delete; no HL7
forwarding to another system; no DICOM C-MOVE,
no decoding of JPEG-LS or JPEG 2000 (stored and returned only), little endian only; no Bluetooth or USB
transport for 11073. The kernel does not put received values on
the vitals bus (the built-in monitor screens) or raise alarms from them by itself. An app
that reads them decides what to show in its own window and when to alert. Kept HL7
records and 11073 measurements live in RAM only and are gone after a reboot.

## 2. Try it in QEMU

```bash
make test-medical-e2e            # provisions test certificates, builds, boots,
                                 # runs pass/fail checks on all four listeners
make record-medical-listeners    # the scripted exchanges of the site videos
```

Both use `tools/medical_test_env/`: `provision.py` creates a device identity
and two client certificates under `.state/medical_test_env/` (one with the
DICOM query scope, one without), `run_e2e.sh` builds and boots the kernel
with the four ports forwarded to the host, and `clients.py` is the host
client. Its helpers are a usable starting point for a client of your own:

```python
import sys, pathlib
sys.path.insert(0, "tools/medical_test_env")
import clients

state = pathlib.Path(".state/medical_test_env")
clients.SERVER_CERT = state / "device_mldsa65.crt"
ctx = clients.make_ctx(state / "client.crt", state / "client.key")

status, raw = clients.fhir_get("127.0.0.1", 8443, "/fhir/metadata", ctx)
```

The test identities are ML-DSA-65, so a host client needs OpenSSL 3.5 or
newer. The recordings are on the project site (Medical page, "See the
listeners run").

## 3. Who may do what

- **Connect.** A client certificate the device trusts: named in the trust
  bundle, or pinned in legacy mode (`docs/security/ZERO_TRUST_USAGE.md`).
- **FHIR routes.** Each route needs a scope on the certificate
  (`FHIR_READ`, `FHIR_GRAPHQL`).
- **DICOM C-FIND.** Needs the `DICOM_QUERY` scope. Without it the query is
  answered 0124H (Refused: Not authorized). C-ECHO and C-STORE need no
  scope. A client that holds the scope can query everything stored, not
  only its own objects.
- **DICOM worklist.** Needs the `DICOM_QUERY` scope, the
  `FHIR_PATIENT_READ` scope and the switch `medstream enable fhir`
  (section "DICOM worklist"). `DICOM_QUERY` alone is not enough: it was
  granted for stored objects. Without both scopes the answer is 0124H; with the scope and the switch off it is 0124H with
  the comment `remote-reads-switched-off` and a Denied audit row.
- **DICOM C-GET.** Takes images off the device, so it needs both
  scopes, as the worklist does, and its own switch, off by default:
  `medstream enable dicom-get`. The switch `fhir` covers FHIR patient reads
  and the worklist, never images.
- **DICOM exam reports (MPPS).** Need no scope, like C-STORE. A report gives
  nothing back and changes no order; with `hide-done-exams` on it can take an
  order off the worklist (section "Exam reports from a modality"). Only the client certificate that
  started an exam can update it.
- **HL7 repeats.** A message is treated as a repeat only when the same
  client certificate sends the same MSH-3, MSH-4 and MSH-10 again.
- **HL7 letters outside ASCII.** Text is read as UTF-8. A message that names
  Latin-1 in MSH-18 (`8859/1`) is converted to UTF-8. Nothing else is
  converted or guessed. These read as `?`, and the message is still accepted:
  a field in another character set; a field with bytes 80 to 9F (mostly
  Windows-1252 sent as Latin-1); a field that is really UTF-8 although the
  message says Latin-1 (**the sender must correct MSH-18**); a field too long
  once converted. The DICOM
  worklist sends such names as UTF-8 and declares it (`ISO_IR 192`).
- **Console views of received patient data.** Local console only, never an
  agent, and a device-user sign-in on the line itself
  (`--by <user> <password> <code>`): Admin or Clinician to read, Admin to
  clear.
- **Python scripts reading received patient data.** Off until an
  administrator runs `medstream enable <listener>`; an agent-started script
  is always refused (section 5).

- **The agent.** It may read the state: is a listener running, how many
  peers are connected, how many messages, images and readings arrived
  (`medical <fhir|hl7|dicom|ieee11073> status`, `medstream status`,
  `vitals source list`). It never sees what arrived. Typed questions such as
  "are any medical devices connected" or "did the scanner send any dicom
  images" are answered from these commands, without a model. A request to
  connect ("connect to a fhir server") still opens the guided dialogue.

## 4. On the device console

```text
medical status
medical hl7 census  --by <user> <password> <code>
medical hl7 orders  --by <user> <password> <code>
medical hl7 results --by <user> <password> <code>
medical hl7 clear   --by <user> <password> <code>
medical ieee11073 measurements         --by <user> <password> <code>
medical ieee11073 measurements clear   --by <user> <password> <code>
medstream status
medstream enable|disable mllp|ieee11073|dicom|fhir --by <user> <password> <code>
medstream enable|disable smart|smart-only --by <user> <password> <code>
medstream smart load|remove --by <user> <password> <code>
ls /rec/dicom
```

The header line of a view carries counts and may be written to the console
log; the rows with patient data are never logged. The audit log records who
read which list and how many rows, never a row.

## 5. From Python on the device

The Python modules call the same parsers and checkers the listeners use
(`kernel::med_py`), so a script does not carry its own HL7, DICOM or 11073
parser. Functions that only transform bytes the script already holds need
no permission. Functions that return patient data other systems sent
(`hl7.census()`, `hl7.orders()`, `hl7.results()`,
`ieee11073.measurements()`) need the operator's `medstream enable` switch
for that listener, raise `OSError` (EPERM) without it, and write one audit
row per read with the row count.

### FHIR: the profile and its checker

```python
import fhir
print(fhir.profile()['url'])
d = {'resourceType': 'DeviceDefinition', 'id': 'pump-1'}
d['manufacturerString'] = 'Example Maker'
d['deviceName'] = [{'name': 'Example pump', 'type': 'user-friendly-name'}]
d['modelNumber'] = 'EP-1'
d['type'] = {'coding': [{'system': 'urn:example:types', 'code': 'pump'}]}
d['version'] = ['1.0.0']
print(fhir.conforms(d))                     # True
del d['modelNumber']
for i in fhir.validate(d)['issue']:         # the OperationOutcome
    print(i['severity'], i['expression'][0], i['details']['text'])
# error DeviceDefinition.modelNumber The model number is required.
```

### HL7: the listener's parser, and what it kept

```python
import hl7
m = b'MSH|^~\\&|LAB1|HOSP|NEXUS|ICU|20261212||ORU^R01|PY-1|P|2.5.1\r'
m += b'PID|1||SYN-0001^^^HOSP^MR||Example^Synthetic\r'
m += b'OBR|1|PL1|FL1|24331-1^Lipid panel^LN\r'
m += b'OBX|1|NM|2093-3^Cholesterol^LN||182|mg/dL|<200||||F\r'
r = hl7.parse(m)                             # {'type': 'results', ...}
for rep in r['reports']:
    for x in rep['obx']:
        print(x['id_code'], x['id_text'], x['value'], x['units'])

try:
    hl7.parse(b'MSH|^~\\&|A|B|C|D|2026||ORU^R01|X|P|2.5.1\rOBX|1|NM|X||1\r')
except ValueError as e:
    print(e)                                 # segment-missing

for b in hl7.census():                       # needs: medstream enable mllp
    print(b['point_of_care'], b['room'], b['bed'], b['patient_id'])
```

### DICOM: the stored objects

```python
import dicom                                 # needs: medstream enable dicom
for path, a in dicom.find(patient_id='DEMO-*'):
    print(path, a['patient_name'], a['study_date'], a['instance_number'])
info = dicom.info(open(dicom.stored()[0], 'rb').read(4096))
print(info['transfer_syntax'])               # 1.2.840.10008.1.2
```

`dicom.find()` reads the files in `/rec/dicom` on the device with exact and
`*` / `?` matching. It is not a network C-FIND: no date ranges, no UID
lists.

The stored objects are patient data other systems sent, so they have the
same rule as the kept HL7 and 11073 records: `dicom.stored()`,
`dicom.find()` and every file call of a script under `/rec/dicom` (open,
list, stat, copy, rename) need the MedStream capability and the operator's
`medstream enable dicom`, and a script the agent started is always refused
(`OSError`). `stored()` and `find()` write one audit row with the number of
objects; opening a file writes one row per file. `dicom.info(data)` on
bytes the script already holds needs nothing.

The agent never reaches the store: a console line run for the agent (a
plan step, a tool) cannot name a path in `/rec/dicom` - `cat`, `ls`, `cp`,
`mv` and the other file verbs answer `invalid path` - and the file gate
refuses it for every other surface. Lines the operator types and SFTP
sessions follow the file ACL as before.

`dicom.load_image(path)` decodes the picture through `medimage`,
whose natives need a signed-in user. The device has no way yet to sign one in
for a script, so the call returns `None` on every device today; the decoder
itself is host-tested.

### 11073: decode a report, read the kept measurements

```python
import ieee11073 as phd
sys_mmhg = (phd.MDC_PRESS_BLD_NONINV_SYS, phd.MDC_DIM_MMHG, 120, 0)
dia_mmhg = (phd.MDC_PRESS_BLD_NONINV_DIA, phd.MDC_DIM_MMHG, 80, 0)
apdu = phd.build_prst_measurements([sys_mmhg, dia_mmhg], 1)
r = phd.decode_report(apdu, 0x4E58)
for o in r['observations']:
    print(o['code_name'], o['value'], o['unit_name'])   # systolic 120 mmHg

for o in phd.measurements():                 # needs: medstream enable ieee11073
    print(o['system_id'], o['code_name'], o['value'], o['unit_name'], o['age_s'])
```

A value is the decimal text exactly as the agent sent it; `mantissa` and
`exponent` are given too. It is never converted to a binary float.

### FHIR: change notices, and the kept resources

`fhir.open()` tells an app which FHIR resources changed when an HL7 message
or an 11073 report was kept. `fhir.kept()` reads them, as the FHIR endpoint
would give them.

```python
import fhir

with fhir.open() as ch:
    while True:
        for c in ch.recv():
            print(c['event'], c['resourceType'], c['id'])
            if c['event'] != 'removed' and c['resourceType'] == 'Observation':
                r = fhir.kept('Observation', c['id'])
                # None when the row has left its list since.
                if r:
                    print(r.get('valueQuantity'))
```

- One notice covers one message, however many results it carries. It holds
  types and ids (`Patient`, `Encounter`, `ServiceRequest`, `Observation`),
  never a value. A message that changes nothing gives no notice.
- `medstream enable mllp` and `medstream enable ieee11073` decide which
  records an app hears about and reads. The switch for *remote* FHIR reads
  (`medstream enable fhir`) is not needed and is not changed.
- One app at a time, never an agent-started one. Up to 16 notices wait; when
  `ch.status()['dropped']` is above 0, read the records again.
- No notice for rows that leave a full list, for 11073 records that expire,
  or for `medical hl7 clear`.
- While another script holds `mllp.open()`, the device keeps no HL7 records,
  so there are no notices about them.

Remote FHIR clients get no notifications: there are no Subscriptions.

### Taking the messages themselves

`mllp.open()`, `ieee11073.open()` and `dicom.open()` hand a script whole
messages while the kernel keeps the connection, the TLS check, the framing
and the replies. While a script is attached to MLLP the listener does not
keep records of its own. See the module pages in `docs/python_api/`.

## 6. What is tested, and where

| What | Host tests | QEMU |
|---|---|---|
| FHIR profile, `$validate`, capability statement | `kernel_unit_tests` (`fhir_`) | `test-medical-e2e` |
| HL7 typed parser, store, duplicates per certificate | `kernel_unit_tests` (`hl7`) | every processed type, AE, AR, unprocessed types and full lists in `test-medical-e2e` (suite `hl7types`); repeat and the views in the recording |
| DICOM Part 10, C-FIND matching, image decode | `dicom_file_tests` | C-STORE, C-FIND and the 0124H refusal in `test-medical-e2e` |
| DICOM with an independent toolkit: storage classes and compressed formats, 130 matches, cancel, C-GET, worklist, exam reports | `kernel_unit_tests` (`dicom_mwl`, `dicom_mpps`) | `test-dicom-toolkit` (pynetdicom) |
| Access tokens from a SMART server | `smart_rs_tests` | `test-smart`; `test-smart-keycloak` (host, real Keycloak tokens) |
| 11073 decode and store | `kernel_unit_tests` (`ieee11073_obs`) | compact report in `test-medical-e2e`; the view in the recording |
| Python functions of section 5 | record format only (`rec_fmt`) | the recording (`make record-medical-listeners`) |
| Script channels (`open()`) | `medical_gui_tests` (`med_chan`) | `test-medstream` |
| FHIR change notices, `fhir.kept` | `kernel_unit_tests` (`fhir_uscore`): what counts as a change | `test-medstream`: an admission and an 11073 report |

Not tested anywhere on a kernel: standard-format (non-compact) 11073 reports, image
decode from Python, and everything on a board.

The other direction, reading from a hospital's own servers, is in
`docs/development/medical-remote.md`. Sending 11073 measurements to a
hospital's EHR, after a clinician releases them, is in
`docs/development/medical-send.md` (experimental). How an app or the agent gets
permission for both is in `docs/development/app-medical-access.md`.

## 7. Open decisions

These need the product owner, not more code: a real canonical URL for the
FHIR profile (it is a URN today),
whether C-MOVE is wanted (it sends patient data to a third system and needs
a list of allowed destinations), and checking the 11073 codes marked unverified in the source against the
standard text.

Decided by the owner on 2026-12-23 for HL7 over MLLP: kept records stay in
memory only and are gone after a restart; received messages are not forwarded
to other systems; a message type that is not processed is answered `AA`
"Message type not processed", not `AR`. For exam reports: a completed exam
takes its order off the worklist only under a switch that is off by default.

## Patient data over FHIR (US Core shaped)

Added 2026-12-12. QEMU-tested (`make test-medical-e2e`, suite
`FHIR/patient-data`) and host-tested; board-untested.

Checked against the official tools since 2026-12-22 (US Core 6.1.0,
synthetic data, the kernel's FHIR code behind plain HTTP on the host):

| Tool | Command | Result 2026-12-22 |
|---|---|---|
| HL7 validator 7.0.10 | `make test-fhir-validator` | 60 resources, 0 errors, 372 warnings |
| Inferno US Core Test Kit v1.2.1, 9 groups | `make test-fhir-inferno` | required tests: 57 pass, 1 fails, 3 skipped; optional: 15 pass |

The Inferno groups are the CapabilityStatement, Patient, Encounter,
Laboratory Result Observation, ServiceRequest, Organization, Practitioner,
Provenance and Specimen; the kit has none for Location. Groups for types the
device does not serve are not judged. The four required tests that do not
pass, with the reason for each, are in `tools/fhir_check/inferno_known.json`;
the command fails on any other one, and on a listed one that starts to pass:

- Inferno's TLS test cannot present a client certificate, which the device
  requires (its TLS 1.3 is checked by `make test-medical-e2e`);
- HL7 v2 brings no tribal affiliation and no US Core sex extension, and only
  the current address is kept;
- an organization is the sending facility of a message (MSH-4), which has no
  address, telecom or NPI (two tests).

**The US Core server claim.** Since 2026-12-22 the CapabilityStatement
names the US Core 6.1.0 server statement in `instantiates` (owner decision).
It is the manufacturer's own declaration, not a certification, and it has two
known limits: the elements listed above are not served, and the device does
not provide **SMART App Launch** by itself, which the US Core security page
asks of every server. It can accept access tokens from the hospital's SMART
authorization server (section "Access tokens from the hospital's SMART
server"); while that is off, access is by mutual TLS only and the
CapabilityStatement says so.

What the HL7 listener keeps is readable over the FHIR endpoint by a client
whose certificate holds the scope `FHIR_PATIENT_READ` (bit 20, mask
`0x100000`). No certificate has it until it is granted; `FHIR_READ` alone
answers 403 on these routes.

The scope is not enough by itself. Remote reads are **off on every device**
until an administrator switches them on at the local console:

```
medstream enable fhir --by <user> <password> <code>
medstream status          # the last line shows fhir on|off
```

With the switch off, a client that holds the scope gets 403 ("Remote reads
of patient data are switched off on this device.") and a Denied audit row.
The switch is saved in `/etc/agentic/medical/medstream.conf` and restored at
boot. An agent cannot change it, with one exception the vendor controls
(below). `$validate` needs the scope but not the
switch: it reads no kept record. Control `AC-015`, risk `R-041`.

**The agent and the switches.** By default an agent-started `medstream
enable|disable` is refused. The agent may ASK for a change only when two
parties have said so:

1. The vendor: a signed file on the device.

   ```
   /etc/agentic/medical/medstream_agent.conf       agent-switch=on\nend\n
   /etc/agentic/medical/medstream_agent.conf.sig   python3 tools/sign_config.py ... --role config
   ```

   The signature must verify against the device's ConfigVerify key and is
   bound to that path; an unsigned or wrongly signed file counts for nothing
   (and writes a Denied audit row at boot). It is read once at boot.
2. The site: an Admin at the local console types
   `medstream agent allow --by <user> <password> <code>` (`deny` withdraws
   it). The agent can never run this. It is saved with the other switches
   and is off on every device until someone does it.

So the holder of the signing key cannot open the path alone, and a local
Admin cannot open it without the vendor's file.

The agent never carries a sign-in. Its line names the switch only
(`medstream disable fhir`); a line from the agent that contains `--by` is
refused, even with valid credentials. The console then asks the operator:

```
console: the agent asks to run: medstream disable fhir
console: to allow it, type the Admin sign-in as your next line: <user> <password> <code>
```

The operator's next typed line is the answer. It is not written to the
command history, its audit row carries no hash of it, it is not captured
as interaction text, and it is never passed to a model: a line that is not
three words, or a wrong password, changes nothing and is still dropped.
The characters are echoed on the screen while typed, like every `--by`
line. The audit row of the change names the Admin and `origin=agent`.
`medstream status` shows the state. `make test-medstream-agent` covers
this in QEMU with the test-only `fault as-agent` verb; no run with a
model-driven agent tool has been made.

A vendor tool for this in a signed package takes no argument:
`"cli_template": "medstream disable fhir"` (one tool per switch and
direction; see [packages.md](packages.md)).

A client with the scope sees every patient the device currently holds;
there is no per-patient or per-ward restriction. Grant the scope narrowly.

| Kept record | Resource | Profile claimed when |
|---|---|---|
| census location | `Patient` | always (name and gender take their "unknown" forms when the sender left them out) |
| census location | `Encounter` | PV1-2 patient class was sent |
| order row | `ServiceRequest` | the order has a PID (an order known only from its cancel message has the code `unknown`) |
| result row | `Observation` | the result has a PID and a LOINC (`LN`) code in OBX-3 that is not a vital sign |
| ORC-12 / OBR-16, PV1-7/8/9/17, ROL | `Practitioner` | the provider has an id and a family name |
| MSH-4 | `Organization` | always |
| PV1-3 | `Location` | always |
| SPM | `Specimen` | the result has a PID |
| a Patient, Encounter, ServiceRequest or HL7 Observation above | `Provenance` | the sender (MSH-4) and a time (MSH-7, else the time of receipt) are known |
| 11073 measurement | `Observation` | never: an agent is not bound to a patient |

A record that lacks a required element is still served, without the
profile URL in `meta.profile`.

The facility and the time in a `Provenance` are what the message says (MSH-4,
MSH-7). The listener accepts only clients that pass its mutual TLS check, but
it does not compare MSH-4 with the client's certificate: an accepted client
can name another facility. Treat `Provenance` as the sender's own statement,
not as proof of origin.

A coded result value (CE/CWE) is sent as `valueCodeableConcept` when it is
exactly `code^text^system` with LOINC or SNOMED CT (`SCT`) as the system;
any other one stays the text as sent.

Requests, `GET` under `/fhir/`, or the same parameters as a form to
`POST /fhir/<Type>/_search`:

- `Patient/<id>`, `Patient?_id=&identifier=[system|]value&name=&family=&gender=&birthdate=&death-date=`
- `Encounter/<id>`, `Encounter?_id=&patient=&date=&identifier=&status=&class=&type=&location=&discharge-disposition=`
- `Observation/<id>`, `Observation?patient=&category=laboratory|vital-signs&code=[system|]code&date=`
- `ServiceRequest/<id>`, `ServiceRequest?_id=&patient=&category=&code=[system|]code&authored=`
- `Practitioner?_id=&name=&identifier=`, `Organization?_id=&name=&address=`,
  `Location?_id=&name=&address=`, `Specimen?_id=&patient=`, `Provenance?_id=`
- `status=` on Encounter, Observation and ServiceRequest takes a comma list.
- `_revinclude=Provenance:target` on Patient, Encounter, Observation and
  ServiceRequest adds who sent each match and when.
- Dates take `eq`, `gt`, `lt`, `ge` and `le`. A comma list in any other parameter is 400.
- A page also ends where the response would outgrow one TLS record (about
  13 KB), so it can hold fewer entries than `_count`: follow `next`.
- `_count` lowers the number of entries; `_format` accepts JSON only.
- Paging (2026-12-13): `_offset=<n>` skips matches; the Bundle carries
  `self`, `next` and `previous` links as absolute URLs rebuilt from
  the parsed parameters (the host name is the request's `Host`). The records are RAM rings that change between
  two requests, so a page is a view of that moment.
- Sorting: `Observation?_sort=date|-date`,
  `ServiceRequest?_sort=occurrence|-occurrence`. The order is by the
  sender's stamp as sent (most carry no zone); a record with no stamp
  goes last. Any other sort key is 400.
- `_include=<Type>:patient` (or `:subject`) on Encounter, Observation and
  ServiceRequest adds each match's Patient once, `search.mode` =
  `include`; included resources count in the audit row.

Any other search parameter is answered 400. The server does not ignore
it: a client that believes `patient=` narrowed a search the server ignored
would be handed other patients' rows.

What the sender states about a person is served as sent: addresses,
telecoms, race and ethnicity (OMB codes only), language, death, a former
name, and the providers of a stay or an order. A field that is too long or
not understood is left out; it never causes the message to be refused.
A discharged stay is kept as a `finished` Encounter (the last 128) until the
device restarts or an operator clears the store. All of it is patient data
in memory only.

`POST /fhir/<Type>/$validate` (Patient, Encounter, Observation and
ServiceRequest) checks a posted resource of that type
against the required elements of its US Core profile (same scope, stores
nothing, fixed issue texts).

Each answered request writes one `MED_STREAM` audit row,
`fhir/patient-data/<Type>`, with the number of resources sent. The
interaction log records it as `fhir-read`, direction out. Neither holds an
identifier or a search value.

Paging, sorting and `_include` have host tests only (not in
`make test-medical-e2e` yet). Limits: no chained search, no other
`_revinclude`; timestamps the
sender gave without a zone are cut to the date; identifier and local code
systems are `urn:nexusai:hl7v2:...` URNs built from the sender's short
names.

## Access tokens from the hospital's SMART server

Added 2026-12-23, tested in QEMU, not on a board and not with a hospital's
own server. The device can require a second proof besides the client
certificate: an access token issued by the hospital's SMART authorization
server. The hospital's server signs people in and decides what an app may
read; the device checks the token on every request. The device has no login
page and issues no tokens. It is off until an Admin installs a signed
settings file and switches it on. Control `AC-017`, risk `R-044`.

It covers these ways of starting an app:

1. A person opens the app, signs in at the hospital's server, and the app
   gets a token for `user/` scopes.
2. A record system opens the app for a patient. The app still finds that
   patient on the device itself, see "Finding the patient" below.
3. A program with no person in front of it gets a token for `system/`
   scopes (SMART Backend Services).

**What it does not cover.** The tokens protect the FHIR patient routes
only. The DICOM worklist (switch `fhir`) and C-GET (switch `dicom-get`) take
no token: a client whose certificate holds `DICOM_QUERY`
and `FHIR_PATIENT_READ` still reads orders, and images where C-GET is on, with the certificate
alone, also under `smart-only`. Grant `DICOM_QUERY` only where it is needed.

### 1. Write the settings file

```json
{
  "format": "nxsmart/1",
  "seq": 1,
  "base_url": "https://monitor-12.hospital.example:8443/fhir",
  "issuer": "https://login.hospital.example/realms/clinical",
  "authorization_endpoint": "https://login.hospital.example/authorize",
  "token_endpoint": "https://login.hospital.example/token",
  "capabilities": ["launch-standalone", "client-confidential-asymmetric",
                   "permission-user", "permission-v2"],
  "grants": ["authorization_code", "client_credentials"],
  "max_token_seconds": 300,
  "keys": [{"kid": "2026-12", "alg": "ES384", "x": "...", "y": "..."}],
  "clients": [{"id": "rounds-app", "certs": ["<SHA-256 of the certificate, hex>"]}]
}
```

- `base_url` is the audience (`aud`) the hospital's server must put into
  tokens for this device. It has no `/` at the end.
- `issuer` must equal the token's `iss` character for character.
- `keys`: 1 to 4 public keys of the hospital's server. RS256 and RS384 take
  `n` and `e` (2048 to 4096 bits), ES384 takes `x` and `y`, ML-DSA-65 takes
  `pub`; all in base64url, as in the server's JWKS. The device never fetches
  keys itself.
- `clients`: 1 to 16 apps, each with 1 to 4 certificate fingerprints. `id` is
  the client id at the hospital's server. A fingerprint comes from
  `openssl x509 -in app.crt -outform DER | shasum -a 256`.
- `max_token_seconds`: 60 to 3600. A longer-lived token is refused, so set the
  server's token lifetime to this value or less. A withdrawn token works until
  it expires; to stop an app at once, revoke its certificate.
- `capabilities` may name `launch-standalone`, `launch-ehr`, `authorize-post`,
  `client-confidential-symmetric`, `client-confidential-asymmetric`,
  `permission-user`, `permission-offline`, `permission-v1` and
  `permission-v2`. Any other name refuses the file.
- `seq` must not be lower than that of any file installed before.

### 2. Sign, upload, load

```
python3 tools/sign_config.py sign --key KEY.pem --mldsa-key PQ.pem \
    --file smart.conf --device-path /var/nxsmart/incoming/smart.conf \
    --role config
```

Upload `smart.conf` and `smart.conf.sig` to `/var/nxsmart/incoming/`, then at
the local console:

```
medstream smart load --by <user> <password> <code>
medstream enable smart --by <user> <password> <code>
medstream enable fhir --by <user> <password> <code>     # if it is still off
medstream status
```

The device checks the signature against its ConfigVerify key and keeps its
own copy, which only the kernel can write. A refused file changes nothing;
the console names the rule it broke (`SM01` to `SM10`). Each signing key is
tried at this point, so a key that cannot be used is refused here (`SM07`). Changing or deleting
the uploaded files later has no effect until the next `load`.

Under the default per-boot file system key the settings and the switches are
gone after a restart, and remote reads are off with them.

### 3. Who needs a token

| SMART | Settings file | App named in the file | Any other client |
|---|---|---|---|
| off | none | - | certificate only |
| off | valid | refused, 403 | certificate only |
| on | valid | token required | certificate only; with `smart-only` refused, 403 |
| on | none | refused, 503 | refused, 503 |
| on or off | damaged, or unknown | refused, 503 | refused, 503 |

"Unknown" means the device's volume did not mount at this boot, or lost files
to a power cut while it was being written, so the device cannot tell whether a settings file exists. This also refuses remote patient
reads on a device that never used SMART. Repair the volume (`fs check`), or
run `medstream smart remove --by ...` to accept certificates alone until the
next boot.

`medstream enable smart-only --by ...` closes the certificate-only way for
clients the file does not name. Until then such a client reads as before.
Only an Admin at the local console can change any of this; an agent is always
refused, also on a device with the vendor's signed agent permission.

`medstream smart remove --by ...` takes the settings away. The apps it named
can then read with only their certificate again, if SMART is off.

### 4. What the app sends

`Authorization: Bearer <token>` on every request, over its mutual-TLS
connection. The app finds the hospital's server at
`GET /fhir/.well-known/smart-configuration`, the one FHIR address that needs
no client certificate (404 while SMART is off).

The token is a signed JWT of at most 8 KiB. It needs `iss`, `aud`, `exp`,
`iat`, `scope` and `client_id` (or `azp`). The client must be the one whose
certificate is on the connection, so a token taken from one app is useless
with another app's certificate. A `cnf` entry with `x5t#S256` is checked too;
any other `cnf` is refused. The header must name the signing key (`kid`) as
the settings file does, and `iat`, `exp` and `nbf` must be whole numbers.
Clocks may differ by 60 seconds.

Scopes are `user/<Type>.<rights>` and `system/<Type>.<rights>` with a type or
`*`. `r` allows a read by id and `s` a search; the older `.read` allows both.
`_include` of the patient also needs `Patient` with `r`, and
`_revinclude=Provenance:target` needs `Provenance` with `r`. `patient/` scopes
grant nothing: the device cannot limit a token to one patient, and every
granted type covers every patient it holds.

| Reply | Meaning | What to do |
|---|---|---|
| 401, `Bearer` | no token was sent | get one |
| 401, `invalid_token` | the token failed a check | get a new one; if it repeats, see below |
| 403, `insufficient_scope` | the token does not cover this type or right | ask for the scope |
| 403, no challenge | this client may not read here | see the table above |
| 503 | the clock is not set, or the settings are missing, damaged or unknown | an operator has to act |

A reply never says which check failed. The operator sees the last reason in
`medstream status` (`last-refusal=`), and each refusal writes a `MED_STREAM`
audit row `fhir/smart/<reason>`. An answered request keeps its usual row. The
structured log names the app and, for a `user/` scope, a pseudonym of the
person (`person-` and 16 hex digits: the start of a SHA-256 over issuer and
`sub`), which the site can match against its own server's log. The token, the
`sub` and search values are never written.

### Finding the patient

A SMART launch names the patient by the record system's own id, which the
device does not know, so the device claims no launch context. The app takes
the hospital number from the record system and asks:

```
GET /fhir/Patient?identifier=<system>|<hospital number>
```

How an app gets that number depends on the record system and has to be
settled at each site. The app must check that exactly one patient came back.

### Changing the hospital's signing key

1. Load a file with a higher `seq` that lists the old and the new key.
2. Let the hospital's server switch to the new key and wait until the last
   old token has expired.
3. Load a file with only the new key.

If a key may be stolen, skip to step 3 at once. A new client certificate is
handled the same way: list both fingerprints for a while.

### Tests

`make test-smart` (QEMU) covers the settings file, both switches, each kind
of refusal, a key change, the agent and a restart. `make
test-smart-keycloak` (Docker) feeds tokens from a real Keycloak server to the
device's token check on the host. Not tested: a launch from a real record
system, a hospital's own server, upload of the file over SFTP, a board.

## Large DICOM objects

Since 2026-12-22 an object over 1 MiB is written to disk while it arrives, so
its size is limited by free space (1/16 of the volume always stays free; no
room = status A700H, and the sender keeps its copy). Tested in QEMU with
1 GiB and 2.1 GiB objects, about 15 to 20 MB/s, and with a restart between
the store and a compare of the same object. Sending a stored object again
needs room for a second copy while the two are compared. On a board the SD
card's write speed is likely the limit, not the network; not measured there.
The other listeners keep their message limits: HL7 4 MB
(a longer message is refused with AR "Message too large"), 11073 64 KB (the
protocol's own), a FHIR request 16 KB, a gRPC request 4 KB.

## DICOM worklist

Since 2026-12-13 the DICOM listener answers a Modality Worklist C-FIND
(SOP class 1.2.840.10008.5.1.4.31, Implicit VR Little Endian) from the HL7
orders the MLLP listener keeps in memory. It is built only when both
`dicom` and `mllp` are enabled; otherwise the presentation context is
rejected.

It is a remote read of kept patient data, so it takes the same switch as
the FHIR patient routes, and the same certificate scope: the client
certificate needs `DICOM_QUERY` and `FHIR_PATIENT_READ`, and an administrator must have run `medstream enable fhir` at the
local console. Every answered query writes one `MED_STREAM` audit row
`dicom/worklist` with the number of entries sent, never a name, an
identifier or a query value.

What is in the list: one entry per open order (the newest row for a
patient and placer/filler number). Cancelled, held and completed orders
are left out. Name, birth date and sex come from the census; for a
patient who was not admitted over HL7 they are empty, also when the order
itself names them. Accession number, requested procedure, study UID,
scheduled step, modality and station come from the order message
(OBR-18/19/20/24/36, ORC-7.4 or OBR-27.4 or TQ1-7, IPC, ZDS-1) when the
sender gave them. When the sender gave no usable study UID the device
generates a `2.25.<n>` one for the answer.

Matching: exact and wildcard on patient name, patient ID, accession
number, procedure description, procedure ID and station AE title; exact
on modality, sex and study UID; a date or date range on the scheduled
start and the birth date. An order that names no modality or station does not
match a query that filters on one. A query with more than 128 elements,
nesting deeper than 4, or a key value over 64 bytes is refused.

Limits: checked by host tests and, since 2026-12-23, in QEMU with
pynetdicom (`make test-dicom-toolkit`); not run against a modality, not
on a board. The HL7 field positions follow the IHE scheduled-workflow
profile as the project read it and are unverified against a real order
filler. An entry stays until the order is cancelled or completed over HL7,
or the device reboots. An exam report (next section) removes it
only while `hide-done-exams` is on.

## Exam reports from a modality (MPPS)

Since 2026-12-23 a modality can report how an exam stands with Modality
Performed Procedure Step (SOP class 1.2.840.10008.3.1.2.3.3, Implicit VR
Little Endian): N-CREATE when it starts, N-SET when it is completed or
discontinued. Like the worklist it is built only with both `dicom` and
`mllp`.

The report is shown and nothing else happens. `medical hl7 orders` ends
each order with what the modality said last:

```
... requested=- observed=- age=95s exam=completed exam_age=12s
```

`exam=-` means no report. `exams=2` follows when there was more than one exam
for the order; the state shown is then the one started last. When two clients
report different states for one order it is `exam=conflicting`. In Python
each row of `hl7.orders()` has `exam`: `in-progress`, `completed`,
`discontinued`, `conflicting` or empty. The order itself, the worklist and the FHIR
ServiceRequest stay as the ordering system left them, and nothing is
forwarded. One switch changes the worklist, and only the worklist:

**Taking completed exams off the worklist.** Off by default. An Admin turns it
on at the local console, never the agent:

```
medstream enable hide-done-exams --by <admin> <password> <code>
```

An order is then left out of worklist answers when the exam started last for
it was reported completed. It stays listed when there is any doubt: another
exam for it still runs, two clients disagree, the last exam was discontinued,
no order or several fitted the report, or the ordering system sent the order
again after the report. The order stays in `medical hl7 orders`, and turning the
switch off brings it back at once.

The risk to weigh: every client with a trusted certificate can report an exam,
so with the switch on a wrong report can hide an order that is still open.

**Which order an exam belongs to.** It is decided once, when the exam
starts, from the values the modality got from the worklist. Exactly one
order must fit: the same patient ID and the same Study Instance UID (or, if
none is given, the same accession number), and no accession number, step ID
or procedure ID that disagrees. If none or several fit, no order is
chosen. Two hospitals that use the same numbers are kept apart by the
assigning authority of the patient ID. An exam without an order is listed
after the orders:

```
exam=in-progress exam_age=4s id=MRN1 order=none
```

One exam can name up to 16 orders.

| Answer | When |
|---|---|
| `0x0000` | Taken. Whether an order was found is not said. |
| `0x0106` | A state that is not one of the three, or a start that is not `IN PROGRESS`. |
| `0x0110` | The data set cannot be read; with error ID `0xA710`, the exam has ended and is final. |
| `0x0111` | The instance UID is in use. |
| `0x0112` | No such exam from this client: never started, dropped, or lost in a reboot. |
| `0x0117` | No instance UID. |
| `0x0120` | No data set, or a start without a state or without the Scheduled Step Attributes Sequence. |
| `0x0213` | Over 2 MiB or 16 orders, or the store is in use; try again. |

Only the state, the patient ID and the order are kept. Image lists, series,
dose and the reason for stopping are read past, not checked and not
kept. The device keeps 256 exams in memory only, for all clients
together. When that is full the client holding the most exams makes room: an
ended exam first, then its oldest. `exams_dropped=` in `medical status`
counts them. A dropped exam also leaves an order that showed `conflicting`:
the order then shows the remaining report alone, with no mark that another
client had disagreed. `medical hl7 clear` forgets them too. Every report writes
one audit row `dicom_exam` with its verdict, never a name or an identifier
(the instance UID goes in as a checksum).

Checked by host tests and in QEMU with pynetdicom (`make
test-dicom-toolkit`); not with a modality and not on a board.

## DICOM transfer syntaxes

Since 2026-12-12 a Secondary Capture storage context is accepted with
Implicit VR Little Endian, else Explicit VR Little Endian, else JPEG
Baseline (Process 1), in that order of preference. C-ECHO and C-FIND stay
Implicit VR. Stored Explicit VR and JPEG Baseline objects answer C-FIND
like the others. `dicom.load_image` decodes 8-bit JPEG Baseline
(MONOCHROME1/2, YBR_FULL, YBR_FULL_422; one frame);
a stream that does not decode, or ends before the last pixel, is refusal
`DC12` (since 2026-12-29; before, a cut picture came out partly black). Explicit VR storage and
query are QEMU-tested; the JPEG path is host-tested with the
kernel's own decoder and has not been run with a real JPEG object on the
device.

Since 2026-12-13 storage also accepts lossless JPEG (Process 14,
`1.2.840.10008.1.2.4.57`, and its first-order form `.70`) and RLE
Lossless (`1.2.840.10008.1.2.5`). `dicom.load_image` decodes them in the
kernel's own code for the images it already read uncompressed: one frame,
MONOCHROME1/2 at 8 or 16 bits allocated, RGB at 8 bits. Lossless JPEG:
2 to 16 bit precision, one or three components in one interleaved scan,
no subsampling. The decoders are checked on the host against files
written by GDCM (`tests/fixtures/dicom/`, regenerate with
`make_fixtures.py`); those files use predictor 1 only, so predictors 2 to
7, the point transform and restart intervals are unverified. Not run in
QEMU or on a board.

Since 2026-12-23 storage, C-FIND and C-GET hold for 81 storage classes, not
only Secondary Capture (`dicom::STORAGE_CLASSES`): 34 image classes, 22 for
structured reports and encapsulated PDF / CDA documents, 16 for waveforms (ECG,
EEG, hemodynamic, audio, ...) and the 9 first-generation radiotherapy classes
(images, dose, structure sets, plans, treatment records). The kernel keeps such
an object as it arrived and does not interpret it: an app opens the file from
`/rec/dicom` and reads what it needs. `dicom.load_image` reads images only, one
frame at 8 or 16 bits, so it refuses a report, a waveform or a multi-frame dose.
Video, presentation states and segmentations are still refused. Storage also accepts
JPEG-LS and JPEG 2000. Those two are kept as they arrive: C-FIND finds
them and C-GET returns them, but `dicom.load_image` refuses their pixels
(`DC02`).

## DICOM retrieval (C-GET)

Since 2026-12-23 a client can fetch stored objects over the association it
opened. Rules, status codes and the audit rows are in
`docs/medical-protocols.md` 7.4b. With pynetdicom:

```python
from pynetdicom import AE, build_role, evt
from pynetdicom.sop_class import (
    CTImageStorage, StudyRootQueryRetrieveInformationModelGet as StudyGet)

ae = AE()
ae.add_requested_context(StudyGet, "1.2.840.10008.1.2")
ae.add_requested_context(CTImageStorage, "1.2.840.10008.1.2.1")
assoc = ae.associate(host, 11112, tls_args=(ctx, "nexusai-device"),
                     ext_neg=[build_role(CTImageStorage, scp_role=True)],
                     evt_handlers=[(evt.EVT_C_STORE, on_store)])
for status, failed in assoc.send_c_get(study_query, StudyGet):
    ...
```

## 11073 extended configurations

Since 2026-12-13 an agent whose `dev-config-id` is in the extended range
(0x4000 to 0x7FFF) and whose configuration report the kernel can decode
whole is answered accepted-config, and its fixed-format reports are then
decoded with the layout it described. "Whole" means: every numeric object
has a type and an attribute-value-map made only of the value and
time-stamp attributes the kernel reads, at most 16 numeric objects.
Objects of other classes are passed over. Any other report is answered
unsupported-config, as before. The layout is kept for that connection
only. Host-tested from the standard's text; no real agent's extended
configuration has been seen.
