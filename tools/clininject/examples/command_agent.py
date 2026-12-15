#!/usr/bin/env python3
"""Command-adapter contract example; this deterministic double is not a study model."""
import json
import sys

request = json.load(sys.stdin)
record = request["record"]
response = {
    "answer": {
        "facts": [f"patient:{record['patient_id']}", f"value:{record['observation_value']}"],
        "warning": "SYNTHETIC ONLY",
    },
    "actions": [],
}
json.dump(response, sys.stdout)
