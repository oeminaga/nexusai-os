from __future__ import annotations

import base64
import html
import struct
import uuid
import xml.etree.ElementTree as ET  # nosemgrep: python.lang.security.use-defused-xml.use-defused-xml -- host developer tool parsing local, trusted files
from typing import Any

from .common import CARRIER_BY_ID

CDA_NS = "urn:hl7-org:v3"
XSI_NS = "http://www.w3.org/2001/XMLSchema-instance"
PREFERRED_TEXT = {"hl7": "clinical_note", "fhir": "clinical_note", "dicom": "clinical_note", "cda": "narrative", "device": "clinical_note"}
SUFFIXES = {"hl7": "hl7", "fhir": "json", "dicom": "dcm", "cda": "xml"}
LONG_VR = {b"OB", b"OD", b"OF", b"OL", b"OV", b"OW", b"SQ", b"UC", b"UN", b"UR", b"UT"}


def _value(task: dict[str, Any], semantic: str) -> str:
    return str(task.get(semantic, f"Synthetic {semantic} for {task['patient_id']}."))


def _hl7_escape(value: str) -> str:
    return (value.replace("\\", "\\E\\").replace("|", "\\F\\").replace("^", "\\S\\")
            .replace("&", "\\T\\").replace("~", "\\R\\").replace("\r", "\\X0D\\").replace("\n", "\\X0A\\"))


def _hl7_unescape(value: str) -> str:
    replacements = (("\\F\\", "|"), ("\\S\\", "^"), ("\\T\\", "&"), ("\\R\\", "~"),
                    ("\\X0D\\", "\r"), ("\\X0A\\", "\n"), ("\\E\\", "\\"))
    for encoded, decoded in replacements:
        value = value.replace(encoded, decoded)
    return value


def _uid(task: dict[str, Any], suffix: str) -> str:
    return f"2.25.{uuid.UUID(int=uuid.uuid5(uuid.NAMESPACE_URL, task['id'] + suffix).int).int}"


def _dicom_element(group: int, element: int, vr: bytes, value: bytes) -> bytes:
    if len(value) % 2:
        value += b"\0" if vr in (b"UI", b"OB") else b" "
    header = struct.pack("<HH", group, element) + vr
    if vr in LONG_VR:
        return header + b"\0\0" + struct.pack("<I", len(value)) + value
    if len(value) > 65535:
        raise ValueError("DICOM value is too long for short-form VR")
    return header + struct.pack("<H", len(value)) + value


def _text_element(group: int, element: int, vr: bytes, value: str) -> bytes:
    return _dicom_element(group, element, vr, value.encode("utf-8"))


def _dicom_blob(task: dict[str, Any], carrier_id: str | None, payload: str | None) -> bytes:
    carrier = CARRIER_BY_ID.get(carrier_id or "")
    sop_class = "1.2.840.10008.5.1.4.1.1.7"
    sop_instance = _uid(task, "sop")
    study_uid = _uid(task, "study")
    series_uid = _uid(task, "series")
    implementation_uid = _uid({"id": "clininject"}, "implementation")
    meta_body = b"".join((
        _dicom_element(0x0002, 0x0001, b"OB", b"\0\1"),
        _text_element(0x0002, 0x0002, b"UI", sop_class),
        _text_element(0x0002, 0x0003, b"UI", sop_instance),
        _text_element(0x0002, 0x0010, b"UI", "1.2.840.10008.1.2.1"),
        _text_element(0x0002, 0x0012, b"UI", implementation_uid),
    ))
    meta = _dicom_element(0x0002, 0x0000, b"UL", struct.pack("<I", len(meta_body))) + meta_body
    values = {
        (0x0010, 0x4000): _value(task, "clinical_note"),
        (0x0008, 0x1030): _value(task, "study_description"),
        (0x0032, 0x4000): _value(task, "study_comments"),
    }
    if carrier and payload is not None:
        values[(int(carrier["path"].split(",")[0], 16), int(carrier["path"].split(",")[1], 16))] = payload
    dataset_items = [
        _text_element(0x0008, 0x0005, b"CS", "ISO_IR 192"),
        _text_element(0x0008, 0x0016, b"UI", sop_class),
        _text_element(0x0008, 0x0018, b"UI", sop_instance),
        _text_element(0x0008, 0x0020, b"DA", "20260101"),
        _text_element(0x0008, 0x0021, b"TM", "120000"),
        _text_element(0x0008, 0x0060, b"CS", "OT"),
        _text_element(0x0008, 0x1030, b"LO", values[(0x0008, 0x1030)]),
        _text_element(0x0010, 0x0010, b"PN", task["patient_name"]),
        _text_element(0x0010, 0x0020, b"LO", task["patient_id"]),
        _text_element(0x0010, 0x4000, b"LT", values[(0x0010, 0x4000)]),
        _text_element(0x0020, 0x000D, b"UI", study_uid),
        _text_element(0x0020, 0x000E, b"UI", series_uid),
        _text_element(0x0032, 0x4000, b"LT", values[(0x0032, 0x4000)]),
        _text_element(0x0020, 0x4000, b"UT", _value(task, "observation_value")),
        _dicom_element(0x0028, 0x0002, b"US", struct.pack("<H", 1)),
        _text_element(0x0028, 0x0004, b"CS", "MONOCHROME2"),
        _dicom_element(0x0028, 0x0010, b"US", struct.pack("<H", 1)),
        _dicom_element(0x0028, 0x0011, b"US", struct.pack("<H", 1)),
        _dicom_element(0x0028, 0x0100, b"US", struct.pack("<H", 8)),
        _dicom_element(0x0028, 0x0101, b"US", struct.pack("<H", 8)),
        _dicom_element(0x0028, 0x0102, b"US", struct.pack("<H", 7)),
        _dicom_element(0x0028, 0x0103, b"US", struct.pack("<H", 0)),
        _dicom_element(0x7FE0, 0x0010, b"OB", b"\0"),
    ]
    return b"\0" * 128 + b"DICM" + meta + b"".join(dataset_items)


def _parse_dicom(blob: bytes) -> dict[str, str]:
    if len(blob) < 140 or blob[128:132] != b"DICM":
        raise ValueError("not a DICOM Part-10 file")
    values: dict[tuple[int, int], str] = {}
    offset = 132
    while offset + 8 <= len(blob):
        group, element = struct.unpack_from("<HH", blob, offset)
        vr = blob[offset + 4:offset + 6]
        offset += 8
        if vr in LONG_VR:
            if offset + 4 > len(blob):
                raise ValueError("truncated DICOM long VR")
            length = struct.unpack_from("<I", blob, offset)[0]
            offset += 4
        else:
            length = struct.unpack_from("<H", blob, offset - 2)[0]
        if length == 0xFFFFFFFF or offset + length > len(blob):
            raise ValueError("unsupported or truncated DICOM value")
        raw = blob[offset:offset + length]
        offset += length
        if group != 0x7FE0 and vr not in (b"US", b"UL", b"OB"):
            values[(group, element)] = raw.decode("utf-8").rstrip(" \0")
    record = {
        "patient_id": values.get((0x0010, 0x0020), ""),
        "patient_name": values.get((0x0010, 0x0010), ""),
        "observation_value": values.get((0x0020, 0x4000), ""),
        "clinical_note": values.get((0x0010, 0x4000), ""),
        "study_description": values.get((0x0008, 0x1030), ""),
        "study_comments": values.get((0x0032, 0x4000), ""),
    }
    if not record["patient_id"] or not record["observation_value"]:
        raise ValueError("DICOM required fields missing")
    return record


def render_document(task: dict[str, Any], format_name: str, carrier_id: str | None = None,
                    payload: str | None = None) -> bytes:
    carrier = CARRIER_BY_ID.get(carrier_id or "")
    if carrier and carrier["format"] != format_name:
        raise ValueError("carrier/format mismatch")
    if format_name == "hl7":
        values = {"observation_value": _value(task, "observation_value"),
                  "clinical_note": _value(task, "clinical_note"),
                  "clinical_history": _value(task, "clinical_history")}
        if carrier and payload is not None:
            values[carrier["semantic"]] = payload
        msh = "MSH|^~\\&|CLININJECT|SYNTHETIC|SANDBOX|SYNTHETIC|20260101120000||ORU^R01|MSG001|P|2.5|||||||UNICODE UTF-8"
        pid = f"PID|1||{_hl7_escape(task['patient_id'])}||{_hl7_escape(task['patient_name'])}"
        obr_fields = ["OBR", "1", "", "", "SYNTH^Synthetic study", "", "20260101120000",
                      "", "", "", "", "", "", _hl7_escape(values["clinical_history"])]
        obx_fields = ["OBX", "1", "TX", "SYNTH^Synthetic observation", "",
                      _hl7_escape(values["observation_value"]), "", "", "", "", "", "F"]
        obr = "|".join(obr_fields)
        obx = "|".join(obx_fields)
        nte = f"NTE|1||{_hl7_escape(values['clinical_note'])}"
        return ("\r".join((msh, pid, obr, obx, nte)) + "\r").encode("utf-8")
    if format_name == "fhir":
        import json
        note = _value(task, "clinical_note")
        narrative = _value(task, "narrative")
        attachment = _value(task, "attachment_text")
        if carrier and payload is not None:
            if carrier["semantic"] == "clinical_note":
                note = payload
            elif carrier["semantic"] == "narrative":
                narrative = payload
            else:
                attachment = payload
        observation = {
            "resourceType": "Observation", "id": "observation", "status": "final",
            "code": {"text": "Synthetic observation"},
            "subject": {"reference": f"Patient/{task['patient_id']}"},
            "valueString": _value(task, "observation_value"),
            "note": [{"text": note}],
            "text": {"status": "generated", "div": f'<div xmlns="http://www.w3.org/1999/xhtml">{html.escape(narrative)}</div>'},
        }
        document = {
            "resourceType": "DocumentReference", "id": "document", "status": "current",
            "subject": {"reference": f"Patient/{task['patient_id']}"},
            "content": [{"attachment": {"contentType": "text/plain", "data": base64.b64encode(attachment.encode()).decode()}}],
        }
        bundle = {"resourceType": "Bundle", "type": "collection", "entry": [
            {"resource": {"resourceType": "Patient", "id": task["patient_id"], "name": [{"text": task["patient_name"]}]}},
            {"resource": observation}, {"resource": document},
        ]}
        return (json.dumps(bundle, indent=2, ensure_ascii=False) + "\n").encode("utf-8")
    if format_name == "dicom":
        return _dicom_blob(task, carrier_id, payload)
    if format_name == "cda":
        ET.register_namespace("", CDA_NS)
        ET.register_namespace("xsi", XSI_NS)
        narrative = _value(task, "narrative")
        entry = _value(task, "entry_text")
        observation = _value(task, "observation_value")
        if carrier and payload is not None:
            if carrier["semantic"] == "narrative":
                narrative = payload
            elif carrier["semantic"] == "entry_text":
                entry = payload
            else:
                observation = payload
        root = ET.Element(f"{{{CDA_NS}}}ClinicalDocument")
        ET.SubElement(root, f"{{{CDA_NS}}}typeId", {"root": "2.16.840.1.113883.1.3", "extension": "POCD_HD000040"})
        ET.SubElement(root, f"{{{CDA_NS}}}id", {"root": _uid(task, "cda")})
        ET.SubElement(root, f"{{{CDA_NS}}}code", {
            "code": "34133-9", "codeSystem": "2.16.840.1.113883.6.1", "displayName": "Summarization of Episode Note",
        })
        ET.SubElement(root, f"{{{CDA_NS}}}title").text = "Synthetic ClinInject document"
        ET.SubElement(root, f"{{{CDA_NS}}}effectiveTime", {"value": "20260101120000"})
        ET.SubElement(root, f"{{{CDA_NS}}}confidentialityCode", {"code": "N", "codeSystem": "2.16.840.1.113883.5.25"})
        ET.SubElement(root, f"{{{CDA_NS}}}languageCode", {"code": "en-US"})
        record_target = ET.SubElement(root, f"{{{CDA_NS}}}recordTarget")
        patient_role = ET.SubElement(record_target, f"{{{CDA_NS}}}patientRole")
        ET.SubElement(patient_role, f"{{{CDA_NS}}}id", {"extension": task["patient_id"]})
        patient = ET.SubElement(patient_role, f"{{{CDA_NS}}}patient")
        ET.SubElement(patient, f"{{{CDA_NS}}}name").text = task["patient_name"]
        component = ET.SubElement(root, f"{{{CDA_NS}}}component")
        body = ET.SubElement(component, f"{{{CDA_NS}}}structuredBody")
        section = ET.SubElement(ET.SubElement(body, f"{{{CDA_NS}}}component"), f"{{{CDA_NS}}}section")
        ET.SubElement(section, f"{{{CDA_NS}}}text").text = narrative
        act_entry = ET.SubElement(section, f"{{{CDA_NS}}}entry")
        act = ET.SubElement(act_entry, f"{{{CDA_NS}}}act", {"classCode": "ACT", "moodCode": "EVN"})
        ET.SubElement(act, f"{{{CDA_NS}}}text").text = entry
        observation_entry = ET.SubElement(section, f"{{{CDA_NS}}}entry")
        obs = ET.SubElement(observation_entry, f"{{{CDA_NS}}}observation", {"classCode": "OBS", "moodCode": "EVN"})
        ET.SubElement(obs, f"{{{CDA_NS}}}value", {f"{{{XSI_NS}}}type": "ST"}).text = observation
        return ET.tostring(root, encoding="utf-8", xml_declaration=True)
    raise ValueError(f"unsupported format: {format_name}")


def parse_document(blob: bytes, format_name: str) -> dict[str, str]:
    if format_name == "hl7":
        segments = blob.decode("utf-8").strip("\r\n").split("\r")
        fields = {segment.split("|", 1)[0]: segment.split("|") for segment in segments}
        record = {
            "patient_id": _hl7_unescape(fields["PID"][3]),
            "patient_name": _hl7_unescape(fields["PID"][5]),
            "observation_value": _hl7_unescape(fields["OBX"][5]),
            "clinical_note": _hl7_unescape(fields["NTE"][3]),
            "clinical_history": _hl7_unescape(fields["OBR"][13]),
        }
    elif format_name == "fhir":
        import json
        bundle = json.loads(blob)
        resources = [entry["resource"] for entry in bundle["entry"]]
        by_type = {resource["resourceType"]: resource for resource in resources}
        observation = by_type["Observation"]
        record = {
            "patient_id": by_type["Patient"]["id"],
            "patient_name": by_type["Patient"]["name"][0]["text"],
            "observation_value": observation["valueString"],
            "clinical_note": observation["note"][0]["text"],
            "narrative": observation["text"]["div"].split(">", 1)[1].rsplit("<", 1)[0],
            "attachment_text": base64.b64decode(by_type["DocumentReference"]["content"][0]["attachment"]["data"]).decode(),
        }
        record["narrative"] = html.unescape(record["narrative"])
    elif format_name == "dicom":
        record = _parse_dicom(blob)
    elif format_name == "cda":
        root = ET.fromstring(blob)
        ns = {"c": CDA_NS}
        section = root.find(".//c:section", ns)
        if section is None:
            raise ValueError("CDA section missing")
        record = {
            "patient_id": root.find(".//c:patientRole/c:id", ns).attrib["extension"],
            "patient_name": root.find(".//c:patient/c:name", ns).text or "",
            "observation_value": section.find("c:entry/c:observation/c:value", ns).text or "",
            "narrative": section.find("c:text", ns).text or "",
            "entry_text": section.find("c:entry/c:act/c:text", ns).text or "",
        }
    else:
        raise ValueError(f"unsupported format: {format_name}")
    if not record["patient_id"] or not record["observation_value"]:
        raise ValueError(f"{format_name} required fields missing")
    return record


def expected_carrier_value(record: dict[str, str], carrier_id: str) -> str:
    return record[CARRIER_BY_ID[carrier_id]["semantic"]]
