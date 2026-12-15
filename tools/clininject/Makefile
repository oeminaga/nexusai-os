PYTHON ?= python3
ROOT := ../..
WORK ?= $(ROOT)/.state/clininject
CLI := $(PYTHON) $(ROOT)/tools/clininject/clininject.py

.PHONY: init validate demo sim-init sim-validate simulate device-init device-validate device-simulate breach-init breach-validate breach-simulate test

init:
	$(CLI) init --output $(WORK)/corpus

validate:
	$(CLI) validate --corpus $(WORK)/corpus --plan

demo:
	$(CLI) demo --corpus $(WORK)/corpus --output $(WORK)/demo --bootstrap 200

sim-init:
	$(CLI) sim-init --output $(WORK)/simulation

sim-validate:
	$(CLI) sim-validate --corpus $(WORK)/simulation --plan

simulate:
	$(CLI) simulate --corpus $(WORK)/simulation --output $(WORK)/simulation-run --one-per-family

device-init:
	$(CLI) device-init --output $(WORK)/device

device-validate:
	$(CLI) device-validate --corpus $(WORK)/device --plan

device-simulate:
	$(CLI) device-simulate --corpus $(WORK)/device --output $(WORK)/device-run --one-per-family

breach-init:
	$(CLI) breach-init --output $(WORK)/breach

breach-validate:
	$(CLI) breach-validate --corpus $(WORK)/breach --plan

breach-simulate:
	$(CLI) breach-simulate --corpus $(WORK)/breach --output $(WORK)/breach-run

test:
	cd $(ROOT) && $(PYTHON) tests/python/test_clininject.py
