# GUI Python Testing Infrastructure

## Overview

This document describes the GUI Python testing infrastructure added to the NexusAI OS project. It provides comprehensive testing capabilities for GUI components, with both hardware-dependent and CI/CD-friendly implementations.

## Test Targets

### `make test-gui-python-ci`

**Purpose:** Run GUI tests in CI/CD environment (headless)

**Features:**
- No display backend required
- Runs in GitHub Actions, GitLab CI, and other CI systems
- Focused on core functionality verification
- Fast execution (~< 1 second)

**Tests Included:**
1. Window Creation - Verifies basic window creation in headless mode
2. Widget Structure - Tests widget hierarchy and composition
3. Event System - Verifies event subscription and dispatch
4. Rendering Pipeline - Tests rendering pipeline initialization
5. Configuration Validation - Validates configuration structs

**Usage:**
```bash
make test-gui-python-ci
```

### `make test-gui-python-hardware`

**Purpose:** Run comprehensive GUI tests with hardware rendering

**Features:**
- Tests with actual display systems available
- Comprehensive widget and rendering tests
- Performance benchmarking
- Resource management verification

**Tests Included:**
1. **Window Creation and Properties** (4 tests)
   - Test window creation and property access
   - Test window visibility control
   - Test window resize functionality
   - Test property queries

2. **Widget Rendering** (5 tests)
   - Test button widget rendering
   - Test label widget rendering
   - Test widget positioning
   - Test widget sizing
   - Test container rendering

3. **Event Handling** (5 tests)
   - Test event subscription
   - Test event dispatch mechanism
   - Test event handler execution
   - Test button click events
   - Test multiple event handlers

4. **Performance** (5 tests)
   - Test rendering speed
   - Test frame timing accuracy
   - Test average frame time calculation
   - Test FPS calculation
   - Test performance monitoring

5. **Resource Cleanup** (5 tests)
   - Test resource creation
   - Test resource cleanup
   - Test batch cleanup operations
   - Test multiple resource managers
   - Test reference counting

**Usage:**
```bash
make test-gui-python-hardware
```

## Test Implementation Details

### CI Tests (`tests/gui_python/test_gui_ci_basic.py`)

Headless implementation for CI/CD pipelines:

```python
class DummyWindow:
    """Headless window without display dependencies"""

class DummyWidget:
    """Mock widget for structure testing"""

class DummyEventSystem:
    """Event system without display binding"""

class RenderingPipeline:
    """Rendering pipeline mock"""
```

### Hardware Tests

#### Window Creation (`tests/gui_python/test_window_creation.py`)
- Tests window instantiation
- Verifies properties (title, dimensions)
- Tests visibility control
- Tests resize operations

#### Widget Rendering (`tests/gui_python/test_widget_rendering.py`)
- Tests various widget types (button, label)
- Tests positioning and sizing
- Tests container/hierarchy operations
- Tests rendering output

#### Event Handling (`tests/gui_python/test_event_handling.py`)
- Tests event subscription model
- Tests event dispatch mechanism
- Tests handler execution
- Tests multiple handlers on same event

#### Performance (`tests/gui_python/test_performance.py`)
- Measures rendering frame times
- Calculates FPS
- Tracks performance metrics
- Uses `time.perf_counter()` for accuracy

#### Resource Cleanup (`tests/gui_python/test_resource_cleanup.py`)
- Tests resource creation/destruction
- Tests cleanup operations
- Tests reference counting
- Prevents resource leaks

## Test Execution Flow

### CI Pipeline Flow
```
make test-gui-python-ci
  └─ tests/gui_python/run_gui_ci_tests.sh
      ├─ test_gui_ci_basic.py --test-window-creation
      ├─ test_gui_ci_basic.py --test-widget-structure
      ├─ test_gui_ci_basic.py --test-event-system
      ├─ test_gui_ci_basic.py --test-rendering-pipeline
      └─ test_gui_ci_basic.py --test-config-validation
```

### Hardware Test Flow
```
make test-gui-python-hardware
  └─ tests/gui_python/run_gui_hardware_tests.sh
      ├─ test_window_creation.py
      ├─ test_widget_rendering.py
      ├─ test_event_handling.py
      ├─ test_performance.py
      └─ test_resource_cleanup.py
```

## Framebuffer Capture Workflow

For widget-level visual review in QEMU, build the kernel with the boot-time framebuffer dump feature enabled:

```bash
cargo build --target aarch64-unknown-none --features boot-widget-capture,display-virtio-gpu
```

Then boot headless and send the serial console to a log file:

```bash
mkdir -p .state/assess
qemu-system-aarch64 \
    -M virt \
    -cpu cortex-a72 \
    -accel tcg,thread=multi \
    -smp 4 \
    -m 2048 \
    -display none \
    -device ramfb \
    -device virtio-gpu-pci \
    -device virtio-keyboard-pci \
    -device virtio-tablet-pci \
    -monitor none \
    -serial file:.state/assess/boot-widget-capture.log \
    -kernel target/aarch64-unknown-none/debug/nexusai
```

Extract the `vga dumphex` frames into viewable images with:

```bash
python3 tools/extract_vga_dumphex.py \
    --input .state/assess/boot-widget-capture.log \
    --output-dir .state/assess/extracted \
    --png
```

Notes:
- The PCI recipe above matches the working discovery path used by the current `TabView` capture flow; a bare `virtio-gpu-device` run may boot without exposing the GPU on this tree.
- The extractor names frames from the nearest `BOOT_WIDGET_CAPTURE_*` marker and the last `GUI_WIDGET_TAB target=...` line when those markers are present.
- `gui_demo.pwr()` is a bounded runtime probe for the real widget event loop; in `boot-widget-capture` builds its summary appears as `GUI_WIDGET_RUNTIME ...` in the serial log.
- Current `boot-widget-capture` runs also emit `GUI_WIDGET_TABS ...` and `GUI_WIDGET_INTERACTIONS ...` summaries through the boot-time remote session, then exercise the actual `gui widgets` CLI path with an autostop hook bracketed by `BOOT_GUI_WIDGETS_BEGIN` and `BOOT_GUI_WIDGETS_DONE` markers.
- Without `--png`, the extractor writes plain `.ppm` files and does not require any extra image tooling.
- On macOS, `--png` works out of the box via `sips` even if Pillow is not installed.

## Integration with Makefile

New targets added to `.PHONY`:
- `test-gui-python-hardware`
- `test-gui-python-ci`

These integrate seamlessly with existing test infrastructure:
```makefile
test-gui-python-hardware:
	@echo "test-gui-python-hardware: Running GUI tests with hardware rendering"
	@bash tests/gui_python/run_gui_hardware_tests.sh

test-gui-python-ci:
	@echo "test-gui-python-ci: Running GUI tests in CI environment (headless)"
	@bash tests/gui_python/run_gui_ci_tests.sh
```

## Guidelines for Adding New Tests

### To add a new CI test:
1. Add test function to `test_gui_ci_basic.py`
2. Add command-line argument in parser
3. Add test to `tests_` list in `run_gui_ci_tests.sh`

### To add a new hardware test:
1. Create new Python test file: `test_<feature>.py`
2. Implement test functions
3. Add to `tests/gui_python/run_gui_hardware_tests.sh`

Example:
```bash
# Add to run_gui_hardware_tests.sh
echo ""
echo "Test N: New Feature"
python3 tests/gui_python/test_new_feature.py
if [ $? -eq 0 ]; then
    echo "✓ New Feature test passed"
else
    echo "✗ New Feature test failed"
    exit 1
fi
```

## Performance Considerations

- **CI Tests:** ~< 1 second execution time
- **Hardware Tests:** 2-5 seconds total execution
- **No external dependencies:** All tests self-contained
- **Deterministic:** No timing-based flakiness

## Troubleshooting

### CI Test Failures
- Check Python version (requires 3.7+)
- Verify no display server access needed
- Ensure no file I/O to system directories

### Hardware Test Failures
- May require graphics libraries installed
- Check performance metrics are reasonable
- Verify system load isn't excessive

### Common Issues
```bash
# Permission denied errors
# → Scripts need execute permission (added via Makefile)

# Module not found errors
# → Check Python path includes tests/ directory

# Timeout errors
# → Increase timeout in Makefile if needed
```

## Future Enhancements

- [ ] Add thread safety tests
- [ ] Add memory profiling
- [ ] Add GPU rendering tests
- [ ] Add accessibility testing
- [ ] Add input device testing
- [ ] Integration with coverage tools

## References

- [Makefile Test Targets](../Makefile)
- [Test Scripts](.)
- [GUI Architecture](../docs/architecture/)
