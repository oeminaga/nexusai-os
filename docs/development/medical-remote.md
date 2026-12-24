# Reading from a hospital's FHIR or HL7 server

The device can look records up on a hospital's own servers: FHIR R4 with
SMART Backend Services sign-in, and HL7 v2 patient queries (IHE PDQ) over
mutual TLS. It only reads. It is off until an administrator sets it up, an
agent can never use it, and answers are not stored on the device.

Tested in QEMU against the test servers of this repository (`make
test-medical-remote`). Not yet run on a board or against a hospital's system.

## What the hospital needs to provide

| For FHIR | For HL7 v2 |
|---|---|
| the server's base address (`https://...`) | host name and port |
| a client id for the device, allowed to read | permission for the device's certificate |
| the SHA-256 of the server's certificate or of its CA | the same |
| TLS 1.3 | TLS 1.3, QBP^Q22 patient queries |

A search sends what you typed, for example a name, to that server. Agree with
the hospital that this is allowed.

## Set it up

At the local console, signed in as an Admin. Values cannot contain spaces.

1. Make the device's keys and give the public halves to the hospital: the key
   set (JWKS) for FHIR, the certificate for HL7. The private halves never
   leave the device.

   ```
   medical remote key --by <admin> <password> <code>
   ```

2. Enter the servers. Use `ca=` for the CA's fingerprint or `leaf=` for the
   server's own certificate.

   ```
   medical remote add fhir ehr https://ehr.example/fhir client=<id> ca=<sha256> --by ...
   medical remote add hl7 mpi mpi.example:2576 leaf=<sha256> --by ...
   ```

   The fingerprint is the SHA-256 of the DER certificate:
   `openssl x509 -in cert.pem -outform DER | openssl dgst -sha256`.

3. Switch it on and test.

   ```
   medical remote on --by ...
   medical remote test ehr --by ...
   ```

Options for `add fhir`: `scope=system/Patient.rs,system/Observation.rs` (the
default is `.read` for all four types) and `token=<https-url>` when the
hospital's sign-in server is another machine; its certificate must come from
the same CA. Options for `add hl7`: `app=` and `facility=` (MSH-5 and MSH-6).

## Read

An Admin or a Clinician, at the local console:

```
medical remote read ehr Patient family=SMITH birthdate=1980-01-01 --by ...
medical remote read ehr Observation patient=<id> code=8867-4 --by ...
medical remote next ehr --by ...
medical remote read ehr Patient/<id> --by ...
medical remote patient mpi family=SMITH birth=19800101 --by ...
```

The types are Patient, Encounter, Observation and ServiceRequest. Every
search must name a patient or a record. If the answer contains another
patient's record, nothing of it is shown. The same holds for a patient search
by birth date (a full date), sex or identifier: a patient who does not match
refuses the answer. A name is not compared, because servers match names in
their own way, so check who was found.

A record asked for by its own id can belong to anyone. Its line therefore
says `patient=`, or `patient=NOT STATED`. A text longer than 400 characters
ends in `[CUT]`. `next` continues only your own last search, and only if that
search succeeded.

From a device script:

```python
import fhir, hl7
page = fhir.remote_search("ehr", "Observation", {"patient": "p1"})
while page:
    for entry in page.get("entry", []):
        print(entry["resource"]["id"])
    page = fhir.remote_next("ehr")   # numbers are text: float("4.10")
patients, more = hl7.remote_patients("mpi", family="SMITH")
```

## What to know

- **Encryption.** TLS 1.3 only. The post-quantum key exchange is offered
  first and used when the server knows it. Classical certificates and key
  exchange are accepted on these connections only.
- **Records of use.** The audit log names the user, a hash of the server's
  name and the number of records. It never holds a name or a value.
- **Reboots.** Servers and keys are saved in the device's encrypted file
  system. With the default key strategy that file system starts empty after a
  reboot, so an image for daily use needs a provisioned key
  (`docs/REFERENCE.md`).
- **Clock.** The device clock must be set.
- **Key change.** `medical remote key renew` makes new keys; the hospital has
  to register them before the next read. The certificate is valid for five
  years.
- **Limits.** Servers with TLS 1.2 only, or with a P-384 server certificate,
  do not work. The device cannot yet take a client certificate issued by the
  hospital's own CA. Eight servers, one request at a time, answers up to
  1 MiB.

## If the saved settings or keys cannot be read

The device does not write over a damaged file, and it does not start again as
if it were new. The same holds for files lost in a power cut. `medical remote
status` says what is wrong and what to do; the start-up note goes to the
console log.

| The console says | What to do |
|---|---|
| `the saved settings could not be read` | Restart the device. If that does not help, `medical remote reset --by <admin> ...`: the server list is then empty and reading is off. Enter the servers again; the keys are kept. |
| `the saved keys could not be read` | Restart the device. If that does not help, `medical remote key renew --by <admin> ...` makes new keys. The hospital must register them. |
| `the keys are NOT saved` | The device could not write its new keys. Do not register them yet. Make room on the device, then repeat `medical remote key --by <admin> ...` until it says `keys saved`. If the device restarts before that, it goes back to the keys it had before. |
| `the file system did not mount` | Restart the device; `fs check` says more. Nothing can be read or changed until then. |

`reset` is refused while the settings can be read.

After a power cut the device cannot always tell a lost file from one that never
existed. The messages can therefore appear on a device where nothing was set up
yet. A restart does not clear them then: use `medical remote reset` and `medical
remote key renew`.

Rules and tests: control `AC-016`, risk `R-043`.
