---
name: medical-peers
description: All connected medical devices and hospital systems at once
examples:
  - are any medical devices connected
  - which medical devices are talking to us
  - check all medical device connections
  - device connectivity check for the ward
tags: [medical, connected]
inject: on-match
tier: advisory
cost_tokens: 150
---
Each step reports a listener and counts, never patient data. Received
messages, images and measurements are shown only to a signed-in operator
at the local console, never to an agent. Switching a channel on or off
and connecting a sensor belong to the operator.

```json
{"name":"medical-peers","steps":[{"id":"phd","cmd":"ieee11073_status"},{"id":"hl7","cmd":"hl7_status"},{"id":"dicom","cmd":"dicom_status"},{"id":"fhir","cmd":"fhir_status"},{"id":"sensor","cmd":"sensor_status"}]}
```
