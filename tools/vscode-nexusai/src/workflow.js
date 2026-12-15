'use strict';

// Editor-side helpers for workflow files. No file rule lives here: the
// check is `tools/nxdev.py workflow check` (rules in tools/nxworkflow.py);
// this module only recognises the file name and reads the refusal line.

const WORKFLOW_FILE = /[^/\\]\.workflow\.(json|yaml|yml)$/;
const PACKAGE_FILE = /[^/\\]\.nxpackage\.(json|yaml|yml)$/;
const REFUSAL = /^nxdev: ((?:WF|PK)\d\d) (.*)$/m;

function isWorkflowFile(fileName) {
  return WORKFLOW_FILE.test(fileName);
}

function isPackageFile(fileName) {
  return PACKAGE_FILE.test(fileName);
}

function refusal(text) {
  const match = REFUSAL.exec(text);
  return match ? { code: match[1], message: match[2] } : null;
}

module.exports = { isPackageFile, isWorkflowFile, refusal };
