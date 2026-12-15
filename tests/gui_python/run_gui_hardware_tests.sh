#!/bin/bash
set -e

echo "GUI Hardware Tests: Starting test suite with hardware GUI rendering"
echo "=================================================="

# Test 1: Window Creation
echo "Test 1: Window Creation and Property Verification"
python3 tests/gui_python/test_window_creation.py
if [ $? -eq 0 ]; then
    echo "✓ Window Creation test passed"
else
    echo "✗ Window Creation test failed"
    exit 1
fi

# Test 2: Widget Rendering
echo ""
echo "Test 2: Widget Rendering"
python3 tests/gui_python/test_widget_rendering.py
if [ $? -eq 0 ]; then
    echo "✓ Widget Rendering test passed"
else
    echo "✗ Widget Rendering test failed"
    exit 1
fi

# Test 3: Event Handling
echo ""
echo "Test 3: Event Handling"
python3 tests/gui_python/test_event_handling.py
if [ $? -eq 0 ]; then
    echo "✓ Event Handling test passed"
else
    echo "✗ Event Handling test failed"
    exit 1
fi

# Test 4: Performance
echo ""
echo "Test 4: Performance"
python3 tests/gui_python/test_performance.py
if [ $? -eq 0 ]; then
    echo "✓ Performance test passed"
else
    echo "✗ Performance test failed"
    exit 1
fi

# Test 5: Cleanup Tests
echo ""
echo "Test 5: Resource Cleanup"
python3 tests/gui_python/test_resource_cleanup.py
if [ $? -eq 0 ]; then
    echo "✓ Resource Cleanup test passed"
else
    echo "✗ Resource Cleanup test failed"
    exit 1
fi

echo ""
echo "=================================================="
echo "GUI Hardware Tests: All tests passed!"
echo "=================================================="
