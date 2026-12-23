#!/usr/bin/env python3
"""The DICOM listener against an independent toolkit (`make test-dicom-toolkit`).

clients.py builds its PDUs by hand, from the same reading of the standard as
the kernel.  This client is pynetdicom / pydicom (pinned in
dicom_toolkit_requirements.txt), so a shared misreading shows up here.  It
runs over the same mutual TLS and drives:

  1. an association that offers the toolkit's whole storage class list
  2. C-STORE of real CT, MR, ultrasound, Secondary Capture, structured
     report, ECG and radiotherapy files from
     pydicom's test set, in every transfer syntax the listener accepts
  3. C-FIND past 64 matches, and a C-CANCEL in the middle of one
  4. C-GET: the bytes that come back are the bytes that were stored; a class
     the client did not offer, an unknown study, an object of many PDUs
  5. a Modality Worklist query for an order that arrived as HL7 over MLLP
  6. exam reports (MPPS) for that order: started, completed, the refusals, and
     how the order view and the worklist look afterwards
  7. the refusals: a client without the grants, and the operator switch off

A toolkit is not a modality and this is not a conformance test.  All data is
synthetic or from pydicom's public test files.
"""

from __future__ import annotations

import argparse
import pathlib
import sys
import tempfile
import time

import pydicom
from pydicom.dataset import Dataset, FileMetaDataset
from pydicom.uid import (
    ExplicitVRLittleEndian,
    ImplicitVRLittleEndian,
    generate_uid,
)
from pynetdicom import AE, StoragePresentationContexts, build_role, evt
from pynetdicom.sop_class import (
    CTImageStorage,
    ModalityPerformedProcedureStep as MPPS,
    ModalityWorklistInformationFind,
    MRImageStorage,
    SecondaryCaptureImageStorage,
    StudyRootQueryRetrieveInformationModelFind as StudyFind,
    StudyRootQueryRetrieveInformationModelGet as StudyGet,
    Verification,
)
from pynetdicom import _config

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import clients  # noqa: E402
from medstream_e2e import PW, Guest  # noqa: E402

# pynetdicom sends a file given by path without re-encoding its data set.
_config.STORE_SEND_CHUNKED_DATASET = True

DATA = pathlib.Path(pydicom.__file__).parent / "data" / "test_files"
# One file per transfer syntax the listener stores; classes mixed on purpose.
FILES = [
    ("CT_small.dcm", "CT, Explicit VR"),
    ("MR_small_implicit.dcm", "MR, Implicit VR"),
    ("examples_rgb_color.dcm", "ultrasound, Explicit VR"),
    ("examples_ybr_color.dcm", "ultrasound multi-frame, JPEG Baseline"),
    ("SC_rgb_jpeg_gdcm.dcm", "Secondary Capture, lossless JPEG"),
    ("MR_small_RLE.dcm", "MR, RLE"),
    ("MR_small_jpeg_ls_lossless.dcm", "MR, JPEG-LS lossless"),
    ("JPEGLSNearLossless_16.dcm", "Secondary Capture, JPEG-LS near-lossless"),
    ("MR_small_jp2klossless.dcm", "MR, JPEG 2000 lossless"),
    ("693_J2KI.dcm", "CT, JPEG 2000"),
    ("test-SR.dcm", "structured report, Explicit VR"),
    ("waveform_ecg.dcm", "12-lead ECG waveform, Explicit VR"),
    ("rtplan.dcm", "radiotherapy plan, Implicit VR"),
    ("rtdose_rle.dcm", "radiotherapy dose, RLE"),
]
MANY = 130
FAMILY = "TOOLKIT^MANY"
GRANT_REFUSED = 0x0124
CANCELLED = 0xFE00
SUB_WARNING = 0xB000


def data_set_bytes(path: pathlib.Path) -> bytes:
    """The encoded data set of a Part 10 file: what follows the file meta."""
    raw = path.read_bytes()
    assert raw[128:132] == b"DICM" and raw[132:136] == b"\x02\x00\x00\x00"
    group_length = int.from_bytes(raw[140:144], "little")
    return raw[144 + group_length :]


def write(ds: Dataset, path: pathlib.Path) -> pathlib.Path:
    ds.save_as(path, enforce_file_format=True)
    return path


def renamed(name: str, study: str, series: str, out: pathlib.Path) -> tuple[pathlib.Path, Dataset]:
    """A copy of a test file under UIDs of this run (several share theirs)."""
    ds = pydicom.dcmread(DATA / name, force=True)
    ds.StudyInstanceUID, ds.SeriesInstanceUID = study, series
    ds.SOPInstanceUID = generate_uid()
    ds.file_meta.MediaStorageSOPInstanceUID = ds.SOPInstanceUID
    ds.PatientName, ds.PatientID = "TOOLKIT^FILES", "TK-1"
    return write(ds, out / name), ds


def small(study: str, number: int, name: str, side: int = 2) -> Dataset:
    ds = Dataset()
    ds.file_meta = FileMetaDataset()
    ds.file_meta.TransferSyntaxUID = ImplicitVRLittleEndian
    ds.file_meta.MediaStorageSOPClassUID = SecondaryCaptureImageStorage
    ds.SOPClassUID = SecondaryCaptureImageStorage
    ds.SOPInstanceUID = ds.file_meta.MediaStorageSOPInstanceUID = generate_uid()
    ds.StudyInstanceUID, ds.SeriesInstanceUID = study, generate_uid()
    ds.StudyDate, ds.StudyTime, ds.StudyID = "20260101", "120000", str(number)
    ds.PatientName, ds.PatientID, ds.AccessionNumber = name, "TK-2", str(number)
    ds.PatientBirthDate = ds.PatientSex = ds.ReferringPhysicianName = ""
    ds.Modality, ds.ConversionType = "OT", "WSD"
    ds.SeriesNumber = ds.InstanceNumber = 1
    ds.SamplesPerPixel, ds.PhotometricInterpretation = 1, "MONOCHROME2"
    ds.Rows = ds.Columns = side
    ds.BitsAllocated = ds.BitsStored = 8
    ds.HighBit, ds.PixelRepresentation = 7, 0
    ds.PixelData = bytes((i * 7 + number) & 0xFF for i in range(side)) * side
    return ds


def query(level: str, **keys: str) -> Dataset:
    ds = Dataset()
    ds.QueryRetrieveLevel = level
    for key, value in keys.items():
        setattr(ds, key, value)
    return ds


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--fifo-in", required=True)
    ap.add_argument("--serial-log", required=True)
    ap.add_argument("--dicom-port", type=int, required=True)
    ap.add_argument("--mllp-port", type=int, required=True)
    ap.add_argument("--state-dir", type=pathlib.Path, required=True)
    ap.add_argument("--server-cert", type=pathlib.Path, required=True)
    args = ap.parse_args()
    clients.SERVER_CERT = args.server_cert
    guest = Guest(args.fifo_in, args.serial_log)
    suite = clients.Suite("DICOM toolkit")
    tmp = pathlib.Path(tempfile.mkdtemp(prefix="dicom-toolkit-", dir=args.state_dir))

    def associate(contexts, cert="client", roles=(), on_store=None):
        ae = AE(ae_title="TOOLKIT")
        ae.acse_timeout = ae.dimse_timeout = ae.network_timeout = 90
        for abstract, syntaxes in contexts:
            ae.add_requested_context(abstract, syntaxes)
        ctx = clients.make_ctx(args.state_dir / f"{cert}.crt", args.state_dir / f"{cert}.key")
        assoc = ae.associate(
            "127.0.0.1",
            args.dicom_port,
            ae_title="NEXUSAI",
            ext_neg=[build_role(uid, scp_role=True) for uid in roles],
            evt_handlers=[(evt.EVT_C_STORE, on_store)] if on_store else [],
            tls_args=(ctx, "nexusai-device"),
        )
        if not assoc.is_established:
            raise clients.CheckFailed("association not established")
        return assoc

    def find(assoc, ds, model=StudyFind):
        out = [(s.get("Status"), i) for s, i in assoc.send_c_find(ds, model)]
        return out[-1][0], [i for s, i in out if s in (0xFF00, 0xFF01)]

    def get(ds, contexts, cert="client", first=None):
        """(status set of the last response, {SOP instance: data set bytes})"""
        got: dict[str, bytes] = {}

        def on_store(event):
            got[event.request.AffectedSOPInstanceUID] = event.request.DataSet.getvalue()
            if first is not None and len(got) == 1:
                first()
            return 0x0000

        assoc = associate(
            [(StudyGet, [ImplicitVRLittleEndian]), *contexts], cert, [uid for uid, _ in contexts], on_store
        )
        last = None
        for status, ident in assoc.send_c_get(ds, StudyGet):
            last = (status, ident)
        alive = assoc.is_established
        assoc.release()
        return last[0], last[1], got, alive

    try:
        print("== DICOM toolkit: storage ==")
        everything = [(c.abstract_syntax, [ImplicitVRLittleEndian]) for c in StoragePresentationContexts[:128]]
        assoc = associate(everything)
        accepted = {c.abstract_syntax for c in assoc.accepted_contexts}
        suite.check(
            f"{len(everything)} storage contexts in one association ({len(accepted)} accepted)",
            {CTImageStorage, MRImageStorage, SecondaryCaptureImageStorage} <= accepted
            and len(accepted) < len(everything),
        )
        assoc.release()

        study, series = generate_uid(), generate_uid()
        stored: dict[str, tuple[pathlib.Path, Dataset]] = {}
        for name, label in FILES:
            path, ds = renamed(name, study, series, tmp)
            assoc = associate([(ds.SOPClassUID, [ds.file_meta.TransferSyntaxUID])])
            status = assoc.send_c_store(path).get("Status")
            assoc.release()
            suite.check(f"C-STORE {label}", status == 0x0000, f"status {status}")
            stored[ds.SOPInstanceUID] = (path, ds)
        big = small(study, 1, "TOOLKIT^FILES", side=3000)
        big.PatientID = "TK-1"
        big_path = write(big, tmp / "big.dcm")
        assoc = associate([(SecondaryCaptureImageStorage, [ImplicitVRLittleEndian])])
        status = assoc.send_c_store(big_path).get("Status")
        suite.check("C-STORE a 9 MB image", status == 0x0000, f"status {status}")
        stored[big.SOPInstanceUID] = (big_path, big)

        print("== DICOM toolkit: query ==")
        many = [generate_uid() for _ in range(MANY)]
        bad = [
            s
            for n, uid in enumerate(many)
            if (s := assoc.send_c_store(small(uid, n, FAMILY)).get("Status")) != 0x0000
        ]
        suite.check(f"{MANY} studies stored on one association", not bad, f"{bad[:3]}")
        assoc.release()

        assoc = associate([(StudyFind, [ImplicitVRLittleEndian]), (Verification, [ImplicitVRLittleEndian])])
        status, rows = find(assoc, query("STUDY", PatientName=FAMILY, StudyInstanceUID="", AccessionNumber=""))
        suite.check(
            f"C-FIND returns all {MANY} studies, each once",
            status == 0x0000 and sorted(r.StudyInstanceUID for r in rows) == sorted(many),
            f"status {status}, {len(rows)} rows",
        )
        status, rows = find(assoc, query("IMAGE", StudyInstanceUID=study, SOPInstanceUID="", SOPClassUID=""))
        suite.check(
            "C-FIND lists every stored object of the study, compressed ones too",
            {(r.SOPInstanceUID, r.SOPClassUID) for r in rows}
            == {(uid, ds.SOPClassUID) for uid, (_, ds) in stored.items()},
            f"status {status}, {len(rows)} rows",
        )
        seen, last = 0, None
        find_ctx = next(c.context_id for c in assoc.accepted_contexts if c.abstract_syntax == StudyFind)
        for status, ident in assoc.send_c_find(query("STUDY", StudyInstanceUID=""), StudyFind, msg_id=77):
            last = status.get("Status")
            if ident is not None:
                seen += 1
                if seen == 1:
                    assoc.send_c_cancel(77, find_ctx)
        suite.check(
            "C-CANCEL ends a query early (0xFE00)", last == CANCELLED and 0 < seen <= MANY, f"{last}, {seen} rows"
        )
        echo = assoc.send_c_echo().get("Status")
        suite.check("the association is usable after the cancel", echo == 0x0000, f"{echo}")
        assoc.release()


        def query_rows() -> int:
            time.sleep(2)
            mark = guest.mark()
            # The audit chain file is binary; the interaction log mirrors
            # each of its rows for this listener by resource name.
            guest.send("log io 200")
            time.sleep(6)
            return guest.since(mark).count("dicom_query")

        before = query_rows()
        assoc = associate([(StudyFind, [ImplicitVRLittleEndian])])
        for _, ident in assoc.send_c_find(query("STUDY", StudyInstanceUID=""), StudyFind):
            if ident is not None:
                assoc.abort()
                break
        after = query_rows()
        suite.check(
            "a client that drops the connection after the first match is in the audit log",
            before > 0 and after == before + 1,
            f"{before} rows before, {after} after",
        )

        print("== DICOM toolkit: C-GET ==")
        wanted: dict[str, set[str]] = {}
        for _, ds in stored.values():
            wanted.setdefault(ds.SOPClassUID, set()).add(ds.file_meta.TransferSyntaxUID)
        # One context per class and syntax: a context accepts one syntax.
        contexts = [(c, [t]) for c, syntaxes in wanted.items() for t in sorted(syntaxes)]
        guest.run(f"user add lab admin {PW}", "", 5)
        time.sleep(3)
        guest.send(f"user confirm lab {PW} 000000")
        time.sleep(3)
        # The image has remote FHIR reads on; that must not release images.
        status, _, got, _ = get(query("STUDY", StudyInstanceUID=study), contexts)
        suite.check(
            "FHIR reads on, C-GET switch never touched: refused 0x0124",
            status.get("Status") == GRANT_REFUSED and not got,
            f"{status}",
        )
        out = guest.run(f"medstream enable dicom-get --by lab {PW} 000000", "medstream enable: ", 30)
        suite.check("operator switches C-GET on", "medstream enable: ok (dicom-get)" in out, out[-200:])
        status, _, got, _ = get(query("STUDY", StudyInstanceUID=study), contexts)
        suite.check(
            f"C-GET of a study: {len(stored)} objects",
            status.get("Status") == 0x0000
            and set(got) == set(stored)
            and status.get("NumberOfCompletedSuboperations") == len(stored),
            f"status {status.get('Status')}, {len(got)} objects",
        )
        different = [uid for uid, (path, _) in stored.items() if got.get(uid) != data_set_bytes(path)]
        suite.check("every object came back byte for byte", not different, f"differ: {len(different)}")
        one = big.SOPInstanceUID
        status, _, got, _ = get(
            query("IMAGE", StudyInstanceUID=study, SeriesInstanceUID=big.SeriesInstanceUID, SOPInstanceUID=one),
            [(SecondaryCaptureImageStorage, [ImplicitVRLittleEndian])],
        )
        suite.check("C-GET of one image", status.get("Status") == 0x0000 and list(got) == [one], f"{status}")
        status, ident, got, alive = get(
            query("STUDY", StudyInstanceUID=study), [(CTImageStorage, [ExplicitVRLittleEndian])]
        )
        failed = ident.get("FailedSOPInstanceUIDList", []) if ident is not None else []
        failed = [failed] if isinstance(failed, str) else list(failed)
        suite.check(
            "only CT offered: the CT arrives, the others are named as failed",
            status.get("Status") == SUB_WARNING and len(got) == 1 and set(failed) == set(stored) - set(got) and alive,
            f"status {status.get('Status')}, {len(got)} objects, {len(failed)} failed",
        )
        status, _, got, _ = get(
            query("STUDY", StudyInstanceUID=generate_uid()), [(CTImageStorage, [ExplicitVRLittleEndian])]
        )
        suite.check("an unknown study: nothing, no error", status.get("Status") == 0x0000 and not got, f"{status}")

        print("== DICOM toolkit: worklist ==")
        # The name comes from the bed census, so the patient is admitted first.
        admit = (
            "MSH|^~\\&|RIS|HOSP|NEXUS|RAD|20261213||ADT^A01|TK0|P|2.5.1\r"
            "PID|1||TKW1^^^HOSP^MR||Toolkit^Worklist||19800229|F\rPV1|1|I|RAD^1^A\r"
        ).encode()
        order = (
            "MSH|^~\\&|RIS|HOSP|NEXUS|RAD|20261213||ORM^O01|TK1|P|2.5.1\r"
            "PID|1||TKW1^^^HOSP^MR||Toolkit^Worklist||19800229|F\r"
            "ORC|NW|TKPL1|TKFL1\rTQ1|1||||||20261214093000\r"
            "OBR|1|TKPL1|TKFL1|71020^Chest X-ray^C4\r"
            "IPC|TKACC1|RP1|1.2.840.99.1|SPS1|CR^Computed Radiography||||XRAY_ROOM1\r"
        ).encode()
        ctx = clients.make_ctx(args.state_dir / "client.crt", args.state_dir / "client.key")
        ack = clients.mllp_send("127.0.0.1", args.mllp_port, ctx, admit)
        suite.check("the HL7 admission is taken (AA)", b"MSA|AA|TK0" in ack, repr(ack[:120]))
        ack = clients.mllp_send("127.0.0.1", args.mllp_port, ctx, order)
        suite.check("the HL7 order is taken (AA)", b"MSA|AA|TK1" in ack, repr(ack[:120]))
        step = Dataset()
        step.Modality, step.ScheduledStationAETitle = "CR", ""
        step.ScheduledProcedureStepStartDate = "20261214"
        step.ScheduledProcedureStepID = ""
        wl = Dataset()
        wl.PatientName = wl.PatientID = wl.AccessionNumber = wl.StudyInstanceUID = ""
        wl.ScheduledProcedureStepSequence = [step]
        worklist = [(ModalityWorklistInformationFind, [ImplicitVRLittleEndian])]
        assoc = associate(worklist)
        status, rows = find(assoc, wl, ModalityWorklistInformationFind)
        mine = [r for r in rows if r.PatientID == "TKW1"]
        suite.check("one worklist entry for the order", status == 0x0000 and len(mine) == 1, f"{status}, {len(mine)}")
        if mine:
            r, s = mine[0], mine[0].ScheduledProcedureStepSequence[0]
            suite.check(
                "it names the patient, accession, study and step",
                (str(r.PatientName).upper(), r.AccessionNumber, r.StudyInstanceUID)
                == ("TOOLKIT^WORKLIST", "TKACC1", "1.2.840.99.1")
                and (s.Modality, s.ScheduledProcedureStepID, s.ScheduledProcedureStepStartDate)
                == ("CR", "SPS1", "20261214"),
                str(r),
            )
        step.Modality = "MR"
        status, rows = find(assoc, wl, ModalityWorklistInformationFind)
        suite.check("another modality: no entry", status == 0x0000 and not rows, f"{status}, {len(rows)}")
        assoc.release()

        print("== DICOM toolkit: exam reports (MPPS) ==")

        def started(patient: str, study_uid: str, accession: str, step_id: str) -> Dataset:
            """The N-CREATE data set of a modality, type 2 attributes empty."""
            ref = Dataset()
            ref.StudyInstanceUID, ref.AccessionNumber = study_uid, accession
            ref.ScheduledProcedureStepID, ref.RequestedProcedureID = step_id, ""
            ref.ReferencedStudySequence = []
            ref.RequestedProcedureDescription = ref.ScheduledProcedureStepDescription = ""
            ref.ScheduledProtocolCodeSequence = []
            ds = Dataset()
            ds.ScheduledStepAttributesSequence = [ref]
            ds.PatientName, ds.PatientID = "Toolkit^Worklist", patient
            ds.PatientBirthDate = ds.PatientSex = ""
            ds.PerformedProcedureStepID = "PPS1"
            ds.PerformedStationAETitle, ds.PerformedStationName = "TOOLKIT", ""
            ds.PerformedProcedureStepStartDate = "20261214"
            ds.PerformedProcedureStepStartTime = "093100"
            ds.PerformedProcedureStepStatus = "IN PROGRESS"
            ds.PerformedProcedureStepEndDate = ds.PerformedProcedureStepEndTime = ""
            ds.Modality, ds.StudyID = "CR", ""
            ds.PerformedSeriesSequence = []
            return ds

        def ended(state: str, images: int = 1) -> Dataset:
            series = Dataset()
            series.SeriesInstanceUID, series.ProtocolName = generate_uid(), "CHEST"
            series.ReferencedImageSequence = []
            for _ in range(images):
                image = Dataset()
                image.ReferencedSOPClassUID = CTImageStorage
                image.ReferencedSOPInstanceUID = generate_uid()
                series.ReferencedImageSequence.append(image)
            ds = Dataset()
            ds.PerformedProcedureStepStatus = state
            ds.PerformedProcedureStepEndDate, ds.PerformedProcedureStepEndTime = "20261214", "094500"
            ds.PerformedSeriesSequence = [series]
            return ds

        def create(assoc, ds, uid):
            return assoc.send_n_create(ds, MPPS, uid)[0]

        def update(assoc, ds, uid):
            return assoc.send_n_set(ds, MPPS, uid)[0]

        def order_view() -> str:
            # The one place that prints patient data; the check at the end
            # leaves these spans out.
            start = guest.mark()
            guest.run(f"medical hl7 orders --by lab {PW} 000000", "medical hl7 orders: ", 30)
            time.sleep(2)
            views.append((start, guest.mark()))
            return guest.since(start)

        views: list[tuple[int, int]] = []
        reports = [(MPPS, [ImplicitVRLittleEndian])]
        exam = generate_uid()
        # The certificate is the grant, as for C-STORE: this one has no other.
        assoc = associate(reports, "client_noquery")
        begin = started("TKW1", "1.2.840.99.1", "TKACC1", "SPS1")
        status = create(assoc, begin, exam)
        suite.check("N-CREATE: the exam has started", status.get("Status") == 0x0000, f"{status}")
        view = order_view()
        suite.check("the order shows the exam as in progress", "placer=TKPL1 " in view
                    and "exam=in-progress exam_age=" in view, view[-400:])
        status = create(assoc, begin, exam)
        suite.check("the same exam again: 0x0111", status.get("Status") == 0x0111, f"{status}")
        other = associate(reports)
        status = update(other, ended("COMPLETED"), exam)
        suite.check("another client cannot end it: 0x0112", status.get("Status") == 0x0112, f"{status}")
        other.release()
        status = update(assoc, ended("FINISHED"), exam)
        suite.check("an unknown state: 0x0106", status.get("Status") == 0x0106, f"{status}")
        # The image list of a large CT: far over a query identifier's limit.
        status = update(assoc, ended("COMPLETED", 3000), exam)
        suite.check("N-SET: completed, with 3000 images listed", status.get("Status") == 0x0000, f"{status}")
        status = update(assoc, ended("DISCONTINUED"), exam)
        suite.check(
            "a completed exam cannot be changed: 0x0110, error 0xA710",
            (status.get("Status"), status.get("ErrorID")) == (0x0110, 0xA710),
            f"{status}",
        )
        status = create(assoc, started("TK-OTHER", "1.2.840.99.1", "TKACC1", "SPS1"), generate_uid())
        suite.check("an exam of another patient is taken", status.get("Status") == 0x0000, f"{status}")
        bad_start = started("TKW1", "1.2.840.99.1", "TKACC1", "SPS1")
        del bad_start.PerformedProcedureStepStatus
        status = create(assoc, bad_start, generate_uid())
        suite.check("a start without a state: 0x0120", status.get("Status") == 0x0120 and assoc.is_established,
                    f"{status}")
        assoc.release()
        view = order_view()
        suite.check("the order shows the exam as completed", "exam=completed exam_age=" in view, view[-400:])
        # The header line has a count called exams= as well.
        row = [x for x in view.splitlines() if "placer=TKPL1 " in x]
        suite.check("the other patient's exam stands alone, tied to no order",
                    "id=TK-OTHER order=none" in view and len(row) == 1 and "exams=" not in row[0], view[-400:])
        step.Modality = "CR"
        assoc = associate(worklist)
        status, rows = find(assoc, wl, ModalityWorklistInformationFind)
        suite.check("a completed exam leaves the worklist as it was",
                    status == 0x0000 and len([r for r in rows if r.PatientID == "TKW1"]) == 1, f"{status}")

        def entries_with(verb: str) -> tuple[str, int]:
            said = guest.run(f"medstream {verb} hide-done-exams --by lab {PW} 000000", f"medstream {verb}: ", 30)
            status, rows = find(assoc, wl, ModalityWorklistInformationFind)
            return said, len([r for r in rows if r.PatientID == "TKW1"]) if status == 0x0000 else -1

        said, left = entries_with("enable")
        suite.check("hide-done-exams on: the completed exam is off the worklist",
                    "medstream enable: ok (hide-done-exams)" in said and left == 0, f"{left} {said[-200:]}")
        suite.check("the order itself is still kept and shown", "exam=completed exam_age=" in order_view())
        said, left = entries_with("disable")
        suite.check("hide-done-exams off: it is back",
                    "medstream disable: ok (hide-done-exams)" in said and left == 1, f"{left} {said[-200:]}")
        assoc.release()

        print("== DICOM toolkit: refusals ==")
        ct = [(CTImageStorage, [ExplicitVRLittleEndian])]
        assoc = associate([(StudyFind, [ImplicitVRLittleEndian]), (Verification, [ImplicitVRLittleEndian])],
                          "client_noquery")
        status, rows = find(assoc, query("STUDY", StudyInstanceUID=study))
        echo = assoc.send_c_echo().get("Status")
        suite.check(
            "a client without the query grant: 0x0124, and the association stays up",
            status == GRANT_REFUSED and not rows and echo == 0x0000,
            f"{status}, {len(rows)} rows, echo {echo}",
        )
        assoc.release()
        status, _, got, alive = get(query("STUDY", StudyInstanceUID=study), ct, "client_noquery")
        suite.check("C-GET without the grants: 0x0124", status.get("Status") == GRANT_REFUSED and not got and alive,
                    f"{status}")

        said: list[str] = []

        def switch_off():
            said.append(guest.run(f"medstream disable dicom-get --by lab {PW} 000000", "medstream disable: ", 30))

        status, _, got, alive = get(query("STUDY", StudyInstanceUID=study), contexts, first=switch_off)
        suite.check("operator switches C-GET off", said and "medstream disable: ok (dicom-get)" in said[0], f"{said}")
        suite.check(
            "a retrieval under way stops after the object in flight",
            status.get("Status") == GRANT_REFUSED and len(got) == 1 and alive,
            f"status {status.get('Status')}, {len(got)} objects",
        )
        status, _, got, _ = get(query("STUDY", StudyInstanceUID=study), ct)
        suite.check("switch off: C-GET refused 0x0124", status.get("Status") == GRANT_REFUSED and not got, f"{status}")
        assoc = associate(worklist)
        step.Modality = "CR"
        status, rows = find(assoc, wl, ModalityWorklistInformationFind)
        suite.check("the worklist has its own switch and still answers", status == 0x0000 and len(rows) >= 1, f"{status}")
        assoc.release()
        # The switch goes off between the two halves of a query: the C-FIND
        # command was allowed, its identifier arrives after.
        assoc = associate([*worklist, (StudyFind, [ImplicitVRLittleEndian])])
        send_pdu, sent, off = assoc.dul.send_pdu, [], []

        def between_the_halves(pdu):
            if len(sent) == 1:
                time.sleep(3)  # queued is not received: let the device take the command
                off.append(guest.run(f"medstream disable fhir --by lab {PW} 000000", "medstream disable: ", 30))
            sent.append(pdu)
            send_pdu(pdu)

        assoc.dul.send_pdu = between_the_halves
        status, rows = find(assoc, wl, ModalityWorklistInformationFind)
        assoc.dul.send_pdu = send_pdu
        suite.check("operator switches remote reads off", off and "medstream disable: ok (fhir)" in off[0], f"{off}")
        suite.check("a worklist query begun before the switch went off: 0x0124, no entry",
                    status == GRANT_REFUSED and not rows, f"{status}, {len(rows)} rows")
        status, rows = find(assoc, wl, ModalityWorklistInformationFind)
        suite.check("switch off: worklist refused 0x0124", status == GRANT_REFUSED and not rows, f"{status}")
        status, rows = find(assoc, query("STUDY", StudyInstanceUID=study))
        suite.check("switch off: C-FIND of stored objects still answers", status == 0x0000 and len(rows) == 1,
                    f"{status}")
        assoc.release()

        raw = pathlib.Path(args.serial_log).read_bytes()
        for start, end in reversed(views):
            raw = raw[:start] + raw[end:]
        console = raw.decode("utf-8", "replace")
        suite.check(
            "no patient name or UID on the console outside the order view",
            not any(w in console for w in ("TOOLKIT^", "Toolkit^", "TKW1", study)),
        )
    except Exception as exc:  # noqa: BLE001 - any failure is a failed check
        suite.check("scenario completed", False, f"{type(exc).__name__}: {exc}")
    print(f"DICOM toolkit: {'FAIL' if suite.failures else 'PASS'}")
    return 1 if suite.failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
