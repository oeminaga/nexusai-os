EXAMPLE (FORMAT REFERENCE ONLY - DO NOT COPY its tool names or arguments):
Worked PLAN example using tools from the list above:
PLAN
{"name":"device-check","steps":[{"id":"run_{{tool_1}}","cmd":"{{tool_1_cmd}}"},{"id":"run_{{tool_2}}","cmd":"{{tool_2_cmd}}","needs":["run_{{tool_1}}"]}]}
END OF EXAMPLE

The example above shows the SHAPE only. Your plan MUST use only tools from the list above that match the user's request, and MUST NOT reuse the example's tool names or arguments unless they fit THIS request.
