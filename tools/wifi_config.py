#!/usr/bin/env python3
"""Generate or apply WiFi configuration commands for NexusAI OS.

This tool helps automate WiFi setup by producing a small CLI script that can be
run inside NexusAI OS (`script run <path>`), or by printing command lines directly.
"""

import argparse
from pathlib import Path


def build_commands(ssid: str, password: str, scan_first: bool) -> list[str]:
    cmds = [
        "wifi on",
    ]
    if scan_first:
        cmds.append("wifi scan")
    cmds.extend(
        [
            f"wifi configure {ssid} {password}",
            "wifi status",
        ]
    )
    return cmds


def main() -> int:
    parser = argparse.ArgumentParser(description="NexusAI OS WiFi configuration helper")
    parser.add_argument("--ssid", required=True, help="WiFi SSID")
    parser.add_argument("--password", required=True, help="WiFi password")
    parser.add_argument(
        "--scan-first",
        action="store_true",
        help="Add a scan command before connecting",
    )
    parser.add_argument(
        "--script",
        default=".state/wifi_config.edge",
        help="Output script path for NexusAI OS script runner",
    )
    parser.add_argument(
        "--print-only",
        action="store_true",
        help="Print commands instead of writing a script file",
    )
    args = parser.parse_args()

    commands = build_commands(args.ssid, args.password, args.scan_first)

    if args.print_only:
        for cmd in commands:
            print(cmd)
        return 0

    out = Path(args.script)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text("\n".join(commands) + "\n", encoding="utf-8")

    print(f"Wrote WiFi script: {out}")
    print("Run in NexusAI OS CLI:")
    print(f"  script run {out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
