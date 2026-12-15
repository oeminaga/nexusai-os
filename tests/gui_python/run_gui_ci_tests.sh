#!/bin/bash
set -e

echo "GUI CI Tests: Starting test suite in CI environment"
echo "=================================================="

# Test 1: Dummy Window Creation (Headless)
echo "Test 1: Dummy Window Creation"
python3 tests/gui_python/test_gui_ci_basic.py --test-window-creation
if [ $? -eq 0 ]; then
    echo "✓ Window Creation test passed"
else
    echo "✗ Window Creation test failed"
    exit 1
fi

# Test 2: Widget Structure (Headless)
echo ""
echo "Test 2: Widget Structure"
python3 tests/gui_python/test_gui_ci_basic.py --test-widget-structure
if [ $? -eq 0 ]; then
    echo "✓ Widget Structure test passed"
else
    echo "✗ Widget Structure test failed"
    exit 1
fi

# Test 3: Event System (Headless)
echo ""
echo "Test 3: Event System"
python3 tests/gui_python/test_gui_ci_basic.py --test-event-system
if [ $? -eq 0 ]; then
    echo "✓ Event System test passed"
else
    echo "✗ Event System test failed"
    exit 1
fi

# Test 4: Rendering Pipeline (Headless)
echo ""
echo "Test 4: Rendering Pipeline"
python3 tests/gui_python/test_gui_ci_basic.py --test-rendering-pipeline
if [ $? -eq 0 ]; then
    echo "✓ Rendering Pipeline test passed"
else
    echo "✗ Rendering Pipeline test failed"
    exit 1
fi

# Test 5: Configuration Validation
echo ""
echo "Test 5: Configuration Validation"
python3 tests/gui_python/test_gui_ci_basic.py --test-config-validation
if [ $? -eq 0 ]; then
    echo "✓ Configuration Validation test passed"
else
    echo "✗ Configuration Validation test failed"
    exit 1
fi

# Test 6: UI Scale Mapping
echo ""
echo "Test 6: UI Scale Mapping"
python3 tests/gui_python/test_gui_ci_basic.py --test-ui-scale-mapping
if [ $? -eq 0 ]; then
    echo "✓ UI Scale Mapping test passed"
else
    echo "✗ UI Scale Mapping test failed"
    exit 1
fi

echo ""
echo "=================================================="
echo "GUI CI Tests: All tests passed!"
echo "=================================================="
