# NexusAI OS — Client Connection Tutorial

This guide shows how to connect an **external application** to a running
NexusAI OS instance using Python, C#, and Java.  Each section covers one
protocol.  The HL7 and 11073 sections have examples in all three languages;
FHIR and DICOM have Python only.  Each section says what was run against
the device and what was not.

> **Network defaults**
>
> | Protocol | Default host | Port | Transport |
> |----------|-------------|------|-----------|
> | FHIR REST (HTTPS) | `<device-ip>` | 8443 | TLS 1.3, client certificate required |
> | HL7 v2 / MLLP | `<device-ip>` | 2575 | TLS 1.3, client certificate required |
> | DICOM | `<device-ip>` | 11112 | TLS 1.3, client certificate required |
> | IEEE 11073 | `<device-ip>` | 11073 | TLS 1.3, client certificate required |
>
> Replace `<device-ip>` with the IP address of your board.

---

## 1. FHIR R4 over HTTPS (TLS on TCP port 8443)

Read this first:

- **Read-only.** The device serves its CapabilityStatement, its own
  DeviceDefinition, the project's profile for it, a GraphQL endpoint and
  `$validate`. A client cannot create, update or delete a resource; there is
  no `POST /fhir/Observation`.
- **Access is the client certificate.** TLS 1.3 with a client certificate
  the device trusts (section 6), and a scope on that certificate per route
  (`FHIR_READ`, `FHIR_GRAPHQL`). The device has no OAuth token endpoint and
  takes no bearer token. (`kernel::smart_auth` is for the opposite
  direction: the device as a client of another FHIR server.)
- **Patient data.** `Patient`, `Encounter`, `Observation` and
  `ServiceRequest` reads of what the HL7 listener keeps need the
  `FHIR_PATIENT_READ` scope and are off on every device until an
  administrator runs `medstream enable fhir` at the local console. Routes,
  search parameters and limits: "Patient data over FHIR" in
  `docs/development/medical-listeners.md`.
- **Routes and `$validate`:** `docs/medical-protocols.md` section 1.6.
- **Test status.** The repository's own client,
  `tools/medical_test_env/clients.py` (`make test-medical-e2e`, QEMU), is
  the only client this endpoint is tested with. Nothing has run on a board
  or against an external FHIR validator. The earlier examples on this page
  (a SMART token from `/oauth/token`, then `POST /fhir/Observation`, in
  Python, C# and Java) were removed: the device has neither route, so they
  could not have worked.

### 1.1 Python, with the repository's client helpers

```python
import sys, pathlib
sys.path.insert(0, "tools/medical_test_env")
import clients

state = pathlib.Path(".state/medical_test_env")       # written by provision.py
clients.SERVER_CERT = state / "device_mldsa65.crt"
ctx = clients.make_ctx(state / "client.crt", state / "client.key")

status, raw = clients.fhir_get("127.0.0.1", 8443, "/fhir/metadata", ctx)
print(status)
```

`fhir_get(host, port, path, ctx, post=<bytes>)` sends a POST with
`Content-Type: application/fhir+json`, which is how `$validate` is called.
The test identities are ML-DSA-65, so the host needs OpenSSL 3.5 or newer.

### 1.2 Other languages

No C# or Java example is given: none has been run against the device. Any
HTTPS client works that can do TLS 1.3 with a client certificate and the
signature and key-agreement algorithms of the device build (ML-DSA-65
certificates and `X25519MLKEM768` by default).

---

## 2. HL7 v2 over MLLP (TCP port 2575)

NexusAI OS listens on TCP 2575.  Send MLLP-wrapped HL7 v2 messages and receive
an ACK reply.

The port speaks **TLS 1.3 only and requires a client certificate the device
trusts** (mTLS).  There is no plaintext mode.  The examples below show the
MLLP framing and the message layout over a plain socket for brevity; to reach
a device, open the socket through your TLS library with your client
certificate and key (TLS 1.3, hybrid `X25519MLKEM768` key agreement — OpenSSL
3.5 or newer).  A working client is `tools/medical_test_env/clients.py`.

What the device does with a message (details and limits:
`docs/medical-protocols.md` §5.5–§5.8):

- `ADT` A01, A02, A03, A04, A06, A07, A08, A11, A12, A13, `ORM^O01`,
  `OML^O21`, `OMG^O19`, `OMI^O23` and `ORU^R01`/`R30`/`R31`/`R32`
  are read in full and kept in RAM (a census, recent orders, recent
  results).  Every other type is acknowledged `AA` after the MSH check and
  not kept.  Nothing is forwarded to another system.
- An `ORU^R01` must contain an `OBR` segment before its `OBX` segments, as in
  the examples; without one the answer is `AE` "Required segment missing".
  An ADT message needs `PID` and `PV1`; an order needs an `ORC`.
- Result status belongs in OBX-11 and the observation time in OBX-14, as the
  examples write them.
- Check MSA-1 in the reply: `AA` accepted, `AE` malformed (MSA-3 says which
  kind: "Message parse error", "Invalid encoding characters", "Required
  segment missing", "Required field missing", "Invalid field value",
  "Receiver busy"), `AR` will never be accepted ("Message exceeds limits",
  "Message too large").  MSA-3 is a fixed text and never quotes your message.
- Give every message its own MSH-10.  A message from the same client
  certificate that repeats the MSH-3, MSH-4 and MSH-10 of one of the last 32
  stored messages is treated as a retry: `AA`, not stored again.

The typed processing is host-tested, and a result message has been through it on a QEMU kernel (`make test-medical-e2e`). It has not run on a board.

MLLP frame format:

```
0x0B <HL7 pipe-delimited text> 0x1C 0x0D
```

---

### 2.1 Python

```python
"""
No external dependencies — uses only the standard library.
"""
import socket

MLLP_SB = b"\x0b"     # Start Block
MLLP_EB = b"\x1c"     # End Block
MLLP_CR = b"\x0d"     # Carriage Return

HOST = "192.168.1.10"
PORT = 2575


def mllp_wrap(hl7: bytes) -> bytes:
    return MLLP_SB + hl7 + MLLP_EB + MLLP_CR


def mllp_unwrap(data: bytes) -> bytes:
    assert data[0:1] == MLLP_SB, "Missing MLLP Start Block"
    assert data[-2:-1] == MLLP_EB and data[-1:] == MLLP_CR, "Missing MLLP End"
    return data[1:-2]


def build_oru_r01(mrn: str, obs_value: str, obs_id: str = "8867-4",
                  obs_name: str = "Heart rate", units: str = "beats/min") -> bytes:
    ts = "20260501120000"
    msg = (
        f"MSH|^~\\&|PYTHON_CLIENT|CLINIC|NEXUSAI|HOSPITAL|{ts}||ORU^R01|MSG001|P|2.5.1\r"
        f"PID|1||{mrn}||Doe^John||19850315|M\r"
        f"OBR|1|||{obs_id}^{obs_name}|||{ts}\r"
        f"OBX|1|NM|{obs_id}^{obs_name}||{obs_value}|{units}||||F|||{ts}\r"
    )
    return msg.encode("ascii")


def send_hl7(hl7_bytes: bytes) -> bytes:
    with socket.create_connection((HOST, PORT), timeout=10) as sock:
        sock.sendall(mllp_wrap(hl7_bytes))

        # Read until MLLP end sequence
        buf = b""
        while True:
            chunk = sock.recv(4096)
            if not chunk:
                break
            buf += chunk
            if MLLP_EB + MLLP_CR in buf:
                break

    return mllp_unwrap(buf)


if __name__ == "__main__":
    oru     = build_oru_r01(mrn="MRN-0042", obs_value="72")
    ack_raw = send_hl7(oru)
    # Parse MSA segment: MSA|AA|MSG001  → AA = accepted
    ack_str = ack_raw.decode("ascii", errors="replace")
    msa     = next(seg for seg in ack_str.split("\r") if seg.startswith("MSA"))
    fields  = msa.split("|")
    code, ctrl_id = fields[1], fields[2]
    print(f"ACK code={code}  msg_control_id={ctrl_id}")
```

---

### 2.2 C#

```csharp
// No external packages needed — uses System.Net.Sockets.

using System;
using System.IO;
using System.Net.Sockets;
using System.Text;

const string Host = "192.168.1.10";
const int    Port = 2575;

static byte[] MllpWrap(byte[] hl7)
{
    var buf = new byte[hl7.Length + 3];
    buf[0] = 0x0B;
    Buffer.BlockCopy(hl7, 0, buf, 1, hl7.Length);
    buf[^2] = 0x1C;
    buf[^1] = 0x0D;
    return buf;
}

static (byte[] payload, int consumed) MllpUnwrap(byte[] data)
{
    if (data[0] != 0x0B) throw new InvalidDataException("Missing MLLP SB");
    int end = Array.IndexOf(data, (byte)0x1C);
    if (end < 0 || data[end + 1] != 0x0D) throw new InvalidDataException("Missing MLLP EB");
    var payload = data[1..end];
    return (payload, end + 2);
}

static byte[] BuildOruR01(string mrn, string obsValue)
{
    string ts  = "20260501120000";
    string msg =
        $"MSH|^~\\&|CSHARP_CLIENT|CLINIC|NEXUSAI|HOSPITAL|{ts}||ORU^R01|MSG002|P|2.5.1\r" +
        $"PID|1||{mrn}||Doe^John||19850315|M\r" +
        $"OBR|1|||8867-4^Heart rate|||{ts}\r" +
        $"OBX|1|NM|8867-4^Heart rate||{obsValue}|beats/min||||F|||{ts}\r";
    return Encoding.ASCII.GetBytes(msg);
}

async Task<byte[]> SendHl7Async(byte[] hl7)
{
    using var tcp    = new TcpClient();
    await tcp.ConnectAsync(Host, Port);
    using var stream = tcp.GetStream();

    var frame = MllpWrap(hl7);
    await stream.WriteAsync(frame);

    // Read until MLLP end sequence
    using var ms = new MemoryStream();
    var tmp = new byte[4096];
    while (true)
    {
        int n = await stream.ReadAsync(tmp);
        ms.Write(tmp, 0, n);
        var buf = ms.ToArray();
        if (buf.Length >= 3 && Array.IndexOf(buf, (byte)0x1C) >= 0)
            break;
    }
    var (payload, _) = MllpUnwrap(ms.ToArray());
    return payload;
}

var oru    = BuildOruR01("MRN-0042", "72");
var ackRaw = await SendHl7Async(oru);
var ackStr = Encoding.ASCII.GetString(ackRaw);
var msa    = Array.Find(ackStr.Split('\r'), s => s.StartsWith("MSA"))!;
Console.WriteLine($"ACK: {msa}");
```

---

### 2.3 Java

```java
// No external dependencies — java.net.Socket only.

import java.io.*;
import java.net.Socket;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;

public class MllpClient {

    private static final String HOST = "192.168.1.10";
    private static final int    PORT = 2575;

    public static byte[] mllpWrap(byte[] hl7) {
        byte[] out = new byte[hl7.length + 3];
        out[0] = 0x0B;
        System.arraycopy(hl7, 0, out, 1, hl7.length);
        out[hl7.length + 1] = 0x1C;
        out[hl7.length + 2] = 0x0D;
        return out;
    }

    public static byte[] mllpUnwrap(byte[] data) {
        if (data[0] != 0x0B) throw new IllegalArgumentException("Missing MLLP SB");
        int eb = -1;
        for (int i = 1; i < data.length - 1; i++) {
            if (data[i] == 0x1C && data[i + 1] == 0x0D) { eb = i; break; }
        }
        if (eb < 0) throw new IllegalArgumentException("Missing MLLP EB/CR");
        return Arrays.copyOfRange(data, 1, eb);
    }

    public static String buildOruR01(String mrn, String obsValue) {
        String ts = "20260501120000";
        return  "MSH|^~\\&|JAVA_CLIENT|CLINIC|NEXUSAI|HOSPITAL|" + ts + "||ORU^R01|MSG003|P|2.5.1\r"
              + "PID|1||" + mrn + "||Doe^John||19850315|M\r"
              + "OBR|1|||8867-4^Heart rate|||" + ts + "\r"
              + "OBX|1|NM|8867-4^Heart rate||" + obsValue + "|beats/min||||F|||" + ts + "\r";
    }

    public static byte[] sendHl7(byte[] hl7) throws IOException {
        try (Socket sock = new Socket(HOST, PORT)) {
            sock.setSoTimeout(10_000);
            var out = sock.getOutputStream();
            var in  = new BufferedInputStream(sock.getInputStream());

            out.write(mllpWrap(hl7));
            out.flush();

            // Read until 0x1C 0x0D
            var buf = new ByteArrayOutputStream();
            int b;
            while ((b = in.read()) != -1) {
                buf.write(b);
                byte[] arr = buf.toByteArray();
                int n = arr.length;
                if (n >= 3 && arr[n - 2] == 0x1C && arr[n - 1] == 0x0D)
                    break;
            }
            return mllpUnwrap(buf.toByteArray());
        }
    }

    public static void main(String[] args) throws Exception {
        String oru    = buildOruR01("MRN-0042", "72");
        byte[] ackRaw = sendHl7(oru.getBytes(StandardCharsets.US_ASCII));
        String ackStr = new String(ackRaw, StandardCharsets.US_ASCII);
        String msa    = Arrays.stream(ackStr.split("\r"))
                              .filter(s -> s.startsWith("MSA"))
                              .findFirst().orElse("(no MSA)");
        System.out.println("ACK: " + msa);
    }
}
```

---

## 3. DICOM (TLS on TCP port 11112)

NexusAI OS is the SCP (the server). A DICOM client (SCU) can verify the
link, store images, query what is stored and fetch it.

Read this first:

- **One transport.** The listener is on TCP port 11112 and speaks TLS 1.3
  only, with a mandatory client certificate (section 6). There is no
  plain-TCP mode and nothing listens on port 104.
- **Access is the client certificate.** AE titles are not checked. A client
  that may store may query everything stored on the device.
- **Services.** Verification (C-ECHO), storage of 81 classes (C-STORE):
  images such as CT, MR, ultrasound and X-ray, structured reports and
  encapsulated documents, waveforms and radiotherapy objects; Study Root FIND
  `1.2.840.10008.5.1.4.1.2.2.1` and GET `1.2.840.10008.5.1.4.1.2.2.3`, and
  Modality Worklist FIND `1.2.840.10008.5.1.4.31`. Everything but storage only
  with Implicit VR Little Endian (`1.2.840.10008.1.2`). Storage also with
  Explicit VR Little Endian, JPEG Baseline, lossless JPEG (Process 14), RLE,
  JPEG-LS and JPEG 2000. Any other class or transfer syntax is rejected in
  the A-ASSOCIATE-AC. The lists are in `docs/medical-protocols.md` 7.1.
- **C-FIND needs a scope.** The client certificate needs the `DICOM_QUERY`
  scope; without it the answer is 0124H. C-ECHO and C-STORE need none.
- **Stored objects are never overwritten.** Sending the same bytes again
  under the same SOP Instance UID is a success; different bytes under a
  stored UID get status `0x0111`. The SOP Class and SOP Instance UID in the
  data set must equal those in the C-STORE command (`0xA900` otherwise).
- **C-FIND** answers at STUDY, SERIES and IMAGE level. PATIENT level is
  refused (`0xA900`). A key the device cannot match is ignored only when it
  is empty; with a value the query is refused (`0xC001`). Keys, matching forms
  and all status codes: `docs/medical-protocols.md` section 7.4.
- **Retrieval is C-GET.** It needs the `DICOM_QUERY` and `FHIR_PATIENT_READ`
  scopes and the operator switch `medstream enable dicom-get`; otherwise
  0124H. Offer a storage context, with the SCP role, for each class and transfer
  syntax you want back: objects are sent as they were stored, never
  converted. C-MOVE is not built.
- **Worklist.** The Modality Worklist is answered from the HL7 orders the
  device keeps. It needs the `DICOM_QUERY` and `FHIR_PATIENT_READ` scopes
  and the operator switch `medstream enable fhir`; otherwise 0124H. Tested
  with pynetdicom in QEMU, not run against a modality
  (`docs/development/medical-listeners.md`, "DICOM worklist").
- **Exam reports (MPPS).** N-CREATE with `IN PROGRESS`, then N-SET with
  `COMPLETED` or `DISCONTINUED` from the same client certificate. Send back
  the patient ID, Study Instance UID, accession number and step ID you got
  from the worklist, or the device cannot tie the exam to its order. No scope
  is needed. An N-SET for an exam the device had to drop (it keeps 256 for all
  clients) is refused as unknown (`docs/development/medical-listeners.md`, "Exam reports from a
  modality (MPPS)").
- **A response can be late.** While the device runs a model inference a
  store or a query waits until it ends. Set the client's DIMSE timeout
  accordingly.
- **Test status.** The repository's own client,
  `tools/medical_test_env/clients.py` (`make test-medical-e2e`, QEMU), is
  the only client these services are tested with. The pynetdicom example
  below and other toolkits (fo-dicom, dcm4che) have not been run against
  the device.

---

### 3.1 Python — pydicom + pynetdicom (not run against the device)

```python
"""
pip install pydicom pynetdicom numpy
Synthetic data only.  Certificate files: see section 6.
"""
import ssl

import numpy as np
from pydicom.dataset import Dataset, FileMetaDataset
from pydicom.uid import ImplicitVRLittleEndian, generate_uid
from pynetdicom import AE
from pynetdicom.sop_class import (
    SecondaryCaptureImageStorage,
    StudyRootQueryRetrieveInformationModelFind,
    Verification,
)

HOST = "192.168.1.10"
PORT = 11112
CALLING_AE = "PYTHON_SCU"
CALLED_AE = "NEXUSAI"

tls = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
tls.minimum_version = ssl.TLSVersion.TLSv1_3
tls.load_verify_locations(cafile="device-cert.pem")
tls.check_hostname = False
tls.load_cert_chain(certfile="client-cert.pem", keyfile="client-key.pem")

ae = AE(ae_title=CALLING_AE)
ae.dimse_timeout = 120  # a store or a query waits while an inference runs
for sop_class in (
    Verification,
    SecondaryCaptureImageStorage,
    StudyRootQueryRetrieveInformationModelFind,
):
    ae.add_requested_context(sop_class, ImplicitVRLittleEndian)


def associate():
    return ae.associate(HOST, PORT, ae_title=CALLED_AE, tls_args=(tls, None))


def c_echo() -> bool:
    assoc = associate()
    if not assoc.is_established:
        return False
    status = assoc.send_c_echo()
    assoc.release()
    return bool(status) and status.Status == 0x0000


def c_store_synthetic(patient_id: str) -> int | None:
    """Store a synthetic 64x64 8-bit Secondary Capture.  Returns the status."""
    ds = Dataset()
    ds.file_meta = FileMetaDataset()
    ds.file_meta.TransferSyntaxUID = ImplicitVRLittleEndian
    ds.SOPClassUID = SecondaryCaptureImageStorage
    ds.SOPInstanceUID = generate_uid()
    ds.StudyInstanceUID = generate_uid()
    ds.SeriesInstanceUID = generate_uid()
    ds.StudyDate = "20240115"
    ds.Modality = "OT"
    ds.ConversionType = "WSD"
    ds.PatientName = "Test^Synthetic"
    ds.PatientID = patient_id
    ds.InstanceNumber = "1"
    ds.SamplesPerPixel = 1
    ds.PhotometricInterpretation = "MONOCHROME2"
    ds.Rows, ds.Columns = 64, 64
    ds.BitsAllocated, ds.BitsStored, ds.HighBit = 8, 8, 7
    ds.PixelRepresentation = 0
    ds.PixelData = np.zeros((64, 64), dtype=np.uint8).tobytes()

    assoc = associate()
    if not assoc.is_established:
        return None
    status = assoc.send_c_store(ds)
    assoc.release()
    return status.Status if status else None


def c_find_studies(patient_id: str) -> list[Dataset]:
    """STUDY-level query.  Empty attributes are returned; set ones are matched."""
    query = Dataset()
    query.QueryRetrieveLevel = "STUDY"
    query.PatientID = patient_id      # exact, or with * and ?
    query.PatientName = ""
    query.StudyDate = ""              # or a range such as "20240101-20241231"
    query.StudyInstanceUID = ""

    found: list[Dataset] = []
    assoc = associate()
    if not assoc.is_established:
        return found
    for status, identifier in assoc.send_c_find(
        query, StudyRootQueryRetrieveInformationModelFind
    ):
        if status and status.Status == 0xFF00 and identifier is not None:
            found.append(identifier)
    assoc.release()
    return found


if __name__ == "__main__":
    print("C-ECHO:", c_echo())
    print("C-STORE status:", c_store_synthetic("TEST-0001"))
    print("studies:", len(c_find_studies("TEST-0001")))
```

---

### 3.2 Other toolkits (fo-dicom, dcm4che)

No example is given for these: none has been run against the device, and
the earlier examples on this page (port 104, plain TCP, CT Image Storage
with Explicit VR Little Endian) could not have worked. Configure any
toolkit with:

- host port 11112, TLS 1.3, the device certificate as trust anchor, and the
  client certificate and key from section 6;
- presentation contexts as listed above;
- Study Root C-FIND at STUDY, SERIES or IMAGE level, with only the keys of
  `docs/medical-protocols.md` section 7.4 carrying values.

---

### 3.3 Reference client in the repository

`tools/medical_test_env/clients.py` builds every PDU by hand (no DICOM
library) and is what the QEMU test runs: association, C-ECHO, C-STORE with
its refusals, C-FIND at all three levels with its refusals, release. Its
checks are listed in `tools/medical_test_env/README.md`.
`tools/medical_test_env/dicom_toolkit_e2e.py` (`make test-dicom-toolkit`)
does the same with pynetdicom, including C-GET and the worklist.

---

## 4. IEEE 11073-20601 PHD agent (TLS on TCP port 11073)

NexusAI OS acts as the **manager**. The examples below are a PHD **agent**
(the device side) so you can run integration tests without real hardware.
They send the same bytes as the repository's own test client,
`tools/medical_test_env/clients.py`.

Read this first:

- **One transport.** The manager listens on TCP port 11073 and speaks
  TLS 1.3 only, with a mandatory client certificate (section 6 of this
  tutorial). There is no
  plain-TCP mode, no Bluetooth (HDP or LE) and no USB transport. This TLS/TCP
  binding is specific to NexusAI OS, so an off-the-shelf 20601 agent needs a
  transport adapter.
- **Framing.** Inside the TLS stream each APDU is `choice (2) | length (2) |
  payload`, big-endian, nothing added. Read 4 bytes, then `length` bytes.
- **Layout.** The APDUs follow the 20601 MDER layout (corrected 2026-12-12;
  agents written against earlier builds must be updated). The layout was
  checked against an open-source reference implementation's headers, not
  against a real agent or a test suite.
- **Tested how.** The byte layouts are covered by host unit tests. These
  three example programs have not been run against a kernel.

### What the agent sends

```text
AARQ   E2 00 | len | 80 00 00 00 | 00 01 | 00 2A | 50 79 | 00 26 |
       80 00 00 00  protocol-version
       80 00        encoding-rules (MDER, required)
       80 00 00 00  nomenclature-version
       00 00 00 00  functional-units
       00 80 00 00  system-type = agent (required)
       00 08 + 8    system-id
       xx xx        dev-config-id
       00 01 01 00  data-req-mode-flags, init-agent-count, init-manager-count
       00 00 00 00  option-list (empty)

PRST   E7 00 | len | octet-string len (2) |
       invoke-id (2) | choice (2) | len (2) |
       obj-handle (2) | event-time (4) | event-type (2) | event-info len (2) | event-info

RLRQ   E4 00 00 02 00 00
```

- `choice` is `0x0100` for an unconfirmed event report and `0x0101` for a
  confirmed one. A confirmed report is answered with a PRST whose choice is
  `0x0201`; an unconfirmed report gets no answer.
- The AARE payload starts with the result: `0` accepted, `3`
  accepted-unknown-config, anything else is a rejection.
- **dev-config-id** decides the answer. `0x4E58` (the NexusAI compact
  configuration) and the standard configurations 400, 700, 800, 1500 and 1700
  get `0`. Any other id gets `3`, and a configuration report is then answered
  with "unsupported-config" (since 2026-12-13 an extended configuration,
  ids 0x4000 to 0x7FFF, whose report the manager can decode whole is
  answered "accepted-config"; host-tested only); variable-format scan reports (`0x0D1E`) from such
  an agent are still accepted and kept.
- The examples use the **NexusAI compact scan report**, private event type
  `0xF001`: `data-req-id (2) | scan-report-no (2) | count (2) | entry-length
  = 10 (2)`, then per entry `handle (2) | code (2) | unit (2) | value i16 (2)
  | precision (2)` (value × 10^-precision).
- Codes used: SpO₂ 19384 and pulse rate 18458 (both **unverified** against
  the standard text), units percent 544 and beats per minute 2720.

Client certificate and CA files: see section 6 of this tutorial.

---

### 4.1 Python

```python
"""
IEEE 11073-20601 PHD agent (pulse oximeter) for the NexusAI manager.
No external dependencies.
"""
import socket, ssl, struct

HOST = "192.168.1.10"
PORT = 11073
CA, CERT, KEY = "ca.pem", "client.pem", "client.key"

NX_CONFIG_COMPACT = 0x4E58
NX_NOTI_SCAN_REPORT_COMPACT = 0xF001
ROIV_CONFIRMED_EVENT_REPORT = 0x0101
RORS_CONFIRMED_EVENT_REPORT = 0x0201
MDC_SPO2, MDC_PULSE = 19384, 18458
MDC_DIM_PCT, MDC_DIM_BPM = 544, 2720


def apdu(choice: int, payload: bytes) -> bytes:
    return struct.pack(">HH", choice, len(payload)) + payload


def build_aarq(system_id: bytes, dev_config_id: int = NX_CONFIG_COMPACT) -> bytes:
    info = (
        b"\x80\x00\x00\x00"      # protocol-version 1
        b"\x80\x00"              # encoding-rules: MDER
        b"\x80\x00\x00\x00"      # nomenclature-version 1
        b"\x00\x00\x00\x00"      # functional-units
        b"\x00\x80\x00\x00"      # system-type: agent
        + b"\x00\x08" + system_id
        + struct.pack(">H", dev_config_id)
        + b"\x00\x01\x01\x00"    # data-req-mode-flags, agent count, manager count
        + b"\x00\x00\x00\x00"    # option-list: empty
    )
    entry = struct.pack(">HH", 0x5079, len(info)) + info
    payload = b"\x80\x00\x00\x00" + struct.pack(">HH", 1, len(entry)) + entry
    return apdu(0xE200, payload)


def build_prst(invoke_id: int, observations) -> bytes:
    """Confirmed compact scan report; observations = [(code, unit, value)]."""
    entries = b"".join(
        b"\x00\x01" + struct.pack(">HHhH", code, unit, value, 0)
        for code, unit, value in observations
    )
    info = b"\x00\x00\x00\x00" + struct.pack(">HH", len(observations), 10) + entries
    event = (
        b"\x00\x00" + b"\xff\xff\xff\xff"
        + struct.pack(">HH", NX_NOTI_SCAN_REPORT_COMPACT, len(info)) + info
    )
    data = struct.pack(">HHH", invoke_id, ROIV_CONFIRMED_EVENT_REPORT, len(event)) + event
    return apdu(0xE700, struct.pack(">H", len(data)) + data)


def recvn(sock, n: int) -> bytes:
    buf = b""
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise ConnectionError("closed")
        buf += chunk
    return buf


def read_apdu(sock):
    choice, length = struct.unpack(">HH", recvn(sock, 4))
    return choice, recvn(sock, length)


def run_agent():
    ctx = ssl.create_default_context(ssl.Purpose.SERVER_AUTH, cafile=CA)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(CERT, KEY)
    with socket.create_connection((HOST, PORT), timeout=10) as raw, \
            ctx.wrap_socket(raw, server_hostname=HOST) as sock:
        # 1. Associate
        sock.sendall(build_aarq(b"\x00\x01\x02\x03\x04\x05\x06\x07"))
        choice, payload = read_apdu(sock)
        result = struct.unpack(">H", payload[:2])[0]
        assert choice == 0xE300 and result in (0, 3), f"{choice:#06x} result={result}"

        # 2. Two confirmed reports; each is answered
        for seq, spo2, pulse in [(1, 98, 72), (2, 97, 75)]:
            sock.sendall(build_prst(seq, [(MDC_SPO2, MDC_DIM_PCT, spo2),
                                          (MDC_PULSE, MDC_DIM_BPM, pulse)]))
            choice, payload = read_apdu(sock)
            # payload = octet-string length (2) | invoke-id (2) | choice (2) | ...
            invoke, rors = struct.unpack(">HH", payload[2:6])
            assert choice == 0xE700 and invoke == seq and rors == RORS_CONFIRMED_EVENT_REPORT

        # 3. Release
        sock.sendall(apdu(0xE400, b"\x00\x00"))
        choice, _ = read_apdu(sock)
        assert choice == 0xE500


if __name__ == "__main__":
    run_agent()
```

---

### 4.2 C#

```csharp
// No external packages. .NET 8+.

using System;
using System.IO;
using System.Linq;
using System.Net.Security;
using System.Net.Sockets;
using System.Security.Authentication;
using System.Security.Cryptography.X509Certificates;

const string Host = "192.168.1.10";
const int    Port = 11073;

const ushort NxConfigCompact = 0x4E58, NxNotiCompact = 0xF001;
const ushort RoivConfirmed = 0x0101, RorsConfirmed = 0x0201;
const ushort MdcSpo2 = 19384, MdcPulse = 18458, DimPct = 544, DimBpm = 2720;

static byte[] U16(int v) => [(byte)(v >> 8), (byte)v];
static byte[] Apdu(int choice, byte[] payload) =>
    [.. U16(choice), .. U16(payload.Length), .. payload];

static byte[] BuildAarq(byte[] systemId, ushort devConfigId)
{
    byte[] info = [
        0x80, 0, 0, 0,          // protocol-version 1
        0x80, 0,                // encoding-rules: MDER
        0x80, 0, 0, 0,          // nomenclature-version 1
        0, 0, 0, 0,             // functional-units
        0, 0x80, 0, 0,          // system-type: agent
        0, 8, .. systemId,
        .. U16(devConfigId),
        0, 1, 1, 0,             // data-req-mode-flags, agent count, manager count
        0, 0, 0, 0];            // option-list: empty
    byte[] entry = [0x50, 0x79, .. U16(info.Length), .. info];
    byte[] payload = [0x80, 0, 0, 0, 0, 1, .. U16(entry.Length), .. entry];
    return Apdu(0xE200, payload);
}

static byte[] BuildPrst(ushort invokeId, (ushort code, ushort unit, short value)[] obs)
{
    byte[] entries = obs.SelectMany(o => (byte[])[
        0, 1, .. U16(o.code), .. U16(o.unit), .. U16(o.value), 0, 0]).ToArray();
    byte[] info = [0, 0, 0, 0, .. U16(obs.Length), 0, 10, .. entries];
    byte[] ev = [0, 0, 0xFF, 0xFF, 0xFF, 0xFF, .. U16(NxNotiCompact), .. U16(info.Length), .. info];
    byte[] data = [.. U16(invokeId), .. U16(RoivConfirmed), .. U16(ev.Length), .. ev];
    return Apdu(0xE700, [.. U16(data.Length), .. data]);
}

static (int choice, byte[] payload) ReadApdu(Stream s)
{
    var h = new byte[4];
    s.ReadExactly(h);
    var p = new byte[(h[2] << 8) | h[3]];
    s.ReadExactly(p);
    return ((h[0] << 8) | h[1], p);
}

using var tcp = new TcpClient(Host, Port);
using var tls = new SslStream(tcp.GetStream());
var clientCert = X509Certificate2.CreateFromPemFile("client.pem", "client.key");
tls.AuthenticateAsClient(new SslClientAuthenticationOptions
{
    TargetHost = Host,
    ClientCertificates = [clientCert],
    EnabledSslProtocols = SslProtocols.Tls13,
    // The device CA must be in the trust store (see section 6).
});

// 1. Associate
tls.Write(BuildAarq([0, 1, 2, 3, 4, 5, 6, 7], NxConfigCompact));
var (choice, payload) = ReadApdu(tls);
int result = (payload[0] << 8) | payload[1];
if (choice != 0xE300 || (result != 0 && result != 3))
    throw new Exception($"association refused: {choice:X4} result={result}");

// 2. Two confirmed reports; each is answered
for (ushort seq = 1; seq <= 2; seq++)
{
    tls.Write(BuildPrst(seq, [(MdcSpo2, DimPct, 98), (MdcPulse, DimBpm, 72)]));
    (choice, payload) = ReadApdu(tls);
    // payload = octet-string length (2) | invoke-id (2) | choice (2) | ...
    int invoke = (payload[2] << 8) | payload[3], rors = (payload[4] << 8) | payload[5];
    if (choice != 0xE700 || invoke != seq || rors != RorsConfirmed)
        throw new Exception("no response to the confirmed report");
}

// 3. Release
tls.Write(Apdu(0xE400, [0, 0]));
(choice, _) = ReadApdu(tls);
Console.WriteLine($"released: {choice:X4} (expect E500)");
```

---

### 4.3 Java

```java
// No external dependencies. Java 17+.
// Run with -Djavax.net.ssl.keyStore=client.p12 -Djavax.net.ssl.keyStorePassword=...
//          -Djavax.net.ssl.trustStore=ca.p12   -Djavax.net.ssl.trustStorePassword=...

import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.OutputStream;
import javax.net.ssl.SSLSocket;
import javax.net.ssl.SSLSocketFactory;

public class Ieee11073Agent {

    private static final String HOST = "192.168.1.10";
    private static final int    PORT = 11073;

    static final int NX_CONFIG_COMPACT = 0x4E58, NX_NOTI_COMPACT = 0xF001;
    static final int ROIV_CONFIRMED = 0x0101, RORS_CONFIRMED = 0x0201;
    static final int MDC_SPO2 = 19384, MDC_PULSE = 18458, DIM_PCT = 544, DIM_BPM = 2720;

    static void u16(ByteArrayOutputStream o, int v) { o.write(v >> 8); o.write(v); }

    static byte[] apdu(int choice, byte[] payload) {
        var o = new ByteArrayOutputStream();
        u16(o, choice); u16(o, payload.length); o.writeBytes(payload);
        return o.toByteArray();
    }

    static byte[] buildAarq(byte[] systemId, int devConfigId) {
        var info = new ByteArrayOutputStream();
        info.writeBytes(new byte[]{(byte) 0x80, 0, 0, 0});   // protocol-version 1
        info.writeBytes(new byte[]{(byte) 0x80, 0});         // encoding-rules: MDER
        info.writeBytes(new byte[]{(byte) 0x80, 0, 0, 0});   // nomenclature-version 1
        info.writeBytes(new byte[]{0, 0, 0, 0});             // functional-units
        info.writeBytes(new byte[]{0, (byte) 0x80, 0, 0});   // system-type: agent
        u16(info, 8); info.writeBytes(systemId);
        u16(info, devConfigId);
        info.writeBytes(new byte[]{0, 1, 1, 0});             // flags, agent count, manager count
        info.writeBytes(new byte[]{0, 0, 0, 0});             // option-list: empty

        var entry = new ByteArrayOutputStream();
        u16(entry, 0x5079); u16(entry, info.size()); entry.writeBytes(info.toByteArray());

        var payload = new ByteArrayOutputStream();
        payload.writeBytes(new byte[]{(byte) 0x80, 0, 0, 0});
        u16(payload, 1); u16(payload, entry.size()); payload.writeBytes(entry.toByteArray());
        return apdu(0xE200, payload.toByteArray());
    }

    /** Confirmed compact scan report; obs = {code, unit, value} triples. */
    static byte[] buildPrst(int invokeId, int[][] obs) {
        var info = new ByteArrayOutputStream();
        info.writeBytes(new byte[]{0, 0, 0, 0});             // data-req-id, scan-report-no
        u16(info, obs.length); u16(info, 10);
        for (int[] o : obs) {
            u16(info, 1); u16(info, o[0]); u16(info, o[1]); u16(info, o[2]); u16(info, 0);
        }
        var ev = new ByteArrayOutputStream();
        u16(ev, 0);                                          // obj-handle
        ev.writeBytes(new byte[]{(byte) 0xFF, (byte) 0xFF, (byte) 0xFF, (byte) 0xFF});
        u16(ev, NX_NOTI_COMPACT); u16(ev, info.size()); ev.writeBytes(info.toByteArray());

        var data = new ByteArrayOutputStream();
        u16(data, invokeId); u16(data, ROIV_CONFIRMED); u16(data, ev.size());
        data.writeBytes(ev.toByteArray());

        var value = new ByteArrayOutputStream();
        u16(value, data.size()); value.writeBytes(data.toByteArray());
        return apdu(0xE700, value.toByteArray());
    }

    record Apdu(int choice, byte[] payload) {}

    static Apdu readApdu(DataInputStream in) throws Exception {
        int choice = in.readUnsignedShort();
        byte[] payload = new byte[in.readUnsignedShort()];
        in.readFully(payload);
        return new Apdu(choice, payload);
    }

    static int be16(byte[] b, int at) { return ((b[at] & 0xFF) << 8) | (b[at + 1] & 0xFF); }

    public static void main(String[] args) throws Exception {
        var factory = (SSLSocketFactory) SSLSocketFactory.getDefault();
        try (SSLSocket sock = (SSLSocket) factory.createSocket(HOST, PORT)) {
            sock.setEnabledProtocols(new String[]{"TLSv1.3"});
            sock.startHandshake();
            OutputStream out = sock.getOutputStream();
            var in = new DataInputStream(sock.getInputStream());

            // 1. Associate
            out.write(buildAarq(new byte[]{0, 1, 2, 3, 4, 5, 6, 7}, NX_CONFIG_COMPACT));
            out.flush();
            Apdu aare = readApdu(in);
            int result = be16(aare.payload(), 0);
            if (aare.choice() != 0xE300 || (result != 0 && result != 3))
                throw new IllegalStateException("association refused, result=" + result);

            // 2. Two confirmed reports; each is answered
            for (int seq = 1; seq <= 2; seq++) {
                out.write(buildPrst(seq, new int[][]{
                    {MDC_SPO2, DIM_PCT, 98}, {MDC_PULSE, DIM_BPM, 72}}));
                out.flush();
                Apdu rsp = readApdu(in);
                // payload = octet-string length (2) | invoke-id (2) | choice (2) | ...
                if (rsp.choice() != 0xE700 || be16(rsp.payload(), 2) != seq
                        || be16(rsp.payload(), 4) != RORS_CONFIRMED)
                    throw new IllegalStateException("no response to the confirmed report");
            }

            // 3. Release
            out.write(apdu(0xE400, new byte[]{0, 0}));
            out.flush();
            System.out.printf("released: %04X (expect E500)%n", readApdu(in).choice());
        }
    }
}
```

---

## 5. Quick reference — dependency matrix

| Protocol | Python | C# | Java |
|----------|--------|----|----|
| FHIR | stdlib only (via `tools/medical_test_env/clients.py`) | no example (see 1.2) | no example (see 1.2) |
| HL7 v2 / MLLP | stdlib only | stdlib only | stdlib only |
| DICOM | `pynetdicom`, `pydicom`, `numpy` (example not run against the device) | no example (see 3.2) | no example (see 3.2) |
| IEEE 11073 | stdlib only | stdlib only | stdlib only |

---

## 6. TLS certificate setup

All four listeners are TLS 1.3 only and require a client certificate.

**Trusting the device.** The device's server certificate is part of its
provisioned identity (`tools/provision_device.py`,
`docs/deployment/FACTORY_PROVISIONING.md`). Give your client that
certificate, or the CA that issued it, as its trust anchor.

**Being trusted by the device.** The device accepts a client certificate
only when it is named in the trust bundle, or pinned in legacy mode, and it
reads the certificate's scopes from there
(`docs/security/ZERO_TRUST_USAGE.md`).

**Test setup.** `tools/medical_test_env/provision.py` writes a device
identity and two client certificates under `.state/medical_test_env/`
(one with the DICOM query scope, one without); `make test-medical-e2e`
uses them. They are ML-DSA-65, so a host client needs OpenSSL 3.5 or newer.
