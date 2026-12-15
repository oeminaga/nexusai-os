#!/usr/bin/env python3

"""Small protobuf helpers for exercising NexusAI OS built-in gRPC services.

This script intentionally avoids external dependencies. It emits and decodes the
protobuf payloads used by the unary gRPC client exposed through the NexusAI OS CLI.

Examples:
  python3 tools/grpc_proto_helper.py encode-health-check --output .state/health.req
  python3 tools/grpc_proto_helper.py decode-health-check-response --input .state/health.resp
  python3 tools/grpc_proto_helper.py decode-device-status --input .state/device.resp
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path


def _encode_varint(value: int) -> bytes:
    if value < 0:
        raise ValueError("varint cannot encode negative values")
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def _decode_varint(data: bytes, offset: int) -> tuple[int, int]:
    shift = 0
    value = 0
    while True:
        if offset >= len(data):
            raise ValueError("truncated varint")
        byte = data[offset]
        offset += 1
        value |= (byte & 0x7F) << shift
        if byte & 0x80 == 0:
            return value, offset
        shift += 7
        if shift > 63:
            raise ValueError("varint too large")


def _encode_tag(field_number: int, wire_type: int) -> bytes:
    return _encode_varint((field_number << 3) | wire_type)


def _encode_bytes_field(field_number: int, value: bytes) -> bytes:
    return _encode_tag(field_number, 2) + _encode_varint(len(value)) + value


def _encode_uint_field(field_number: int, value: int) -> bytes:
    return _encode_tag(field_number, 0) + _encode_varint(value)


def encode_health_check_request(service: str) -> bytes:
    if not service:
        return b""
    return _encode_bytes_field(1, service.encode("utf-8"))


def decode_health_check_response(data: bytes) -> dict[str, object]:
    status_map = {
        0: "UNKNOWN",
        1: "SERVING",
        2: "NOT_SERVING",
        3: "SERVICE_UNKNOWN",
    }
    offset = 0
    status_value = None
    while offset < len(data):
        tag, offset = _decode_varint(data, offset)
        field_number = tag >> 3
        wire_type = tag & 0x07
        if field_number == 1 and wire_type == 0:
            status_value, offset = _decode_varint(data, offset)
        else:
            offset = _skip_field(data, offset, wire_type)
    return {
        "status": status_map.get(status_value, "UNKNOWN"),
        "status_code": status_value,
    }


def decode_device_status(data: bytes) -> dict[str, object]:
    result: dict[str, object] = {}
    offset = 0
    while offset < len(data):
        tag, offset = _decode_varint(data, offset)
        field_number = tag >> 3
        wire_type = tag & 0x07
        if wire_type == 0:
            value, offset = _decode_varint(data, offset)
            if field_number == 2:
                result["uptime_seconds"] = value
            elif field_number == 3:
                result["secure_boot"] = bool(value)
            elif field_number == 4:
                result["total_rpcs"] = value
            elif field_number == 5:
                result["total_connections"] = value
        elif wire_type == 2:
            size, offset = _decode_varint(data, offset)
            end = offset + size
            if end > len(data):
                raise ValueError("truncated bytes field")
            value = data[offset:end]
            offset = end
            if field_number == 1:
                result["device_id"] = value.decode("utf-8", "replace")
            elif field_number == 6:
                result["firmware_version"] = value.decode("utf-8", "replace")
        else:
            offset = _skip_field(data, offset, wire_type)
    return result


def _skip_field(data: bytes, offset: int, wire_type: int) -> int:
    if wire_type == 0:
        _, offset = _decode_varint(data, offset)
        return offset
    if wire_type == 1:
        end = offset + 8
    elif wire_type == 2:
        size, offset = _decode_varint(data, offset)
        end = offset + size
    elif wire_type == 5:
        end = offset + 4
    else:
        raise ValueError(f"unsupported wire type: {wire_type}")
    if end > len(data):
        raise ValueError("truncated field")
    return end


def _write_file(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)


def _read_file(path: Path) -> bytes:
    return path.read_bytes()


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="NexusAI OS gRPC protobuf helper")
    sub = parser.add_subparsers(dest="command", required=True)

    enc_health = sub.add_parser("encode-health-check", help="write a HealthCheckRequest payload")
    enc_health.add_argument("--service", default="", help="optional service name")
    enc_health.add_argument("--output", required=True, help="output protobuf payload path")

    dec_health = sub.add_parser("decode-health-check-response", help="decode HealthCheckResponse payload")
    dec_health.add_argument("--input", required=True, help="input protobuf payload path")

    dec_device = sub.add_parser("decode-device-status", help="decode DeviceStatus payload")
    dec_device.add_argument("--input", required=True, help="input protobuf payload path")

    return parser


def main() -> int:
    parser = _build_parser()
    args = parser.parse_args()

    if args.command == "encode-health-check":
        payload = encode_health_check_request(args.service)
        _write_file(Path(args.output), payload)
        print(f"wrote {len(payload)} bytes to {args.output}")
        return 0

    if args.command == "decode-health-check-response":
        decoded = decode_health_check_response(_read_file(Path(args.input)))
        print(json.dumps(decoded, indent=2, sort_keys=True))
        return 0

    if args.command == "decode-device-status":
        decoded = decode_device_status(_read_file(Path(args.input)))
        print(json.dumps(decoded, indent=2, sort_keys=True))
        return 0

    parser.error("unknown command")
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
