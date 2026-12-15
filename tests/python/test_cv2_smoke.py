#!/usr/bin/env python3
"""
test_cv2_smoke.py — Quick smoke test for cv2 module on NexusAI OS

Tests basic cv2 functionality:
- Module import
- VideoCapture creation (camera mode)
- Frame capture
- Property getters
- Display function
- Resource cleanup

Run in NexusAI OS:
  nexusai> python import os; exec(open('test_cv2_smoke.py').read())
"""

cv2 = __import__('cv2')

try:
    _camera = __import__('_camera')
    HAS_CAMERA = True
except ImportError:
    HAS_CAMERA = False

def test_import():
    """Test cv2 module can be imported."""
    print("[TEST] cv2 import... OK")

def test_camera_capture():
    """Test camera VideoCapture creation and basic operations."""
    print("[TEST] Creating VideoCapture for camera 0...")
    cap = cv2.VideoCapture(0, width=640, height=480, fps=30)

    if not cap.isOpened():
        if HAS_CAMERA:
            print("[FAIL] VideoCapture failed to open camera")
            return False
        print("[TEST] Camera backend unavailable on host-tier runtime... SKIP")
        return True

    print("[TEST] VideoCapture opened... OK")

    # Test property getters
    width = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
    height = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
    fps = int(cap.get(cv2.CAP_PROP_FPS))

    print(f"[TEST] Camera properties: {width}x{height} @ {fps}fps... OK")

    # Test frame capture
    print("[TEST] Capturing frame...")
    ret, frame = cap.read()

    if not ret:
        print("[FAIL] Failed to capture frame")
        cap.release()
        return False

    if not isinstance(frame, bytes):
        print(f"[FAIL] Frame is not bytes (got {type(frame)})")
        cap.release()
        return False

    expected_size = width * height * 3  # RGB888
    if len(frame) != expected_size:
        print(f"[FAIL] Frame size mismatch: expected {expected_size}, got {len(frame)}")
        cap.release()
        return False

    print(f"[TEST] Frame captured ({len(frame)} bytes)... OK")

    # Test display (won't show anything in headless mode, but shouldn't crash)
    print("[TEST] Testing imshow...")
    cv2.imshow("Smoke Test", frame, width, height)
    print("[TEST] imshow... OK")

    # Cleanup
    cap.release()
    print("[TEST] Camera released... OK")

    return True

def test_video_file_stub():
    """Test VideoCapture with file path (placeholder test)."""
    print("[TEST] Testing file VideoCapture (stub)...")
    # Note: No video files embedded by default, so just test API
    try:
        cap = cv2.VideoCapture("/nonexistent.mjpeg")
        # Should not crash even if file doesn't exist
        cap.release()
        print("[TEST] File VideoCapture API... OK")
    except Exception as e:
        print(f"[FAIL] File VideoCapture raised exception: {e}")
        return False

    return True

def test_constants():
    """Test cv2 constants are defined."""
    print("[TEST] Testing cv2 constants...")
    constants = [
        'CAP_PROP_FRAME_WIDTH',
        'CAP_PROP_FRAME_HEIGHT',
        'CAP_PROP_FPS',
        'CAP_PROP_POS_FRAMES',
        'CAP_PROP_FRAME_COUNT'
    ]

    for const in constants:
        if not hasattr(cv2, const):
            print(f"[FAIL] Missing constant: {const}")
            return False

    print("[TEST] Constants defined... OK")
    return True

def run_all_tests():
    """Run all smoke tests."""
    print("=" * 60)
    print("NexusAI OS cv2 Smoke Test Suite")
    print("=" * 60)

    tests = [
        ("Import", test_import),
        ("Constants", test_constants),
        ("Camera Capture", test_camera_capture),
        ("File VideoCapture", test_video_file_stub),
    ]

    passed = 0
    failed = 0

    for name, test_func in tests:
        print(f"\n--- {name} ---")
        try:
            result = test_func()
            if result is None or result:
                passed += 1
                print(f"✓ {name} PASSED")
            else:
                failed += 1
                print(f"✗ {name} FAILED")
        except Exception as e:
            failed += 1
            print(f"✗ {name} EXCEPTION: {e}")

    print("\n" + "=" * 60)
    print(f"Results: {passed} passed, {failed} failed")
    print("=" * 60)

    return failed == 0

if __name__ == "__main__":
    success = run_all_tests()
    print("\n[RESULT]", "ALL TESTS PASSED ✓" if success else "SOME TESTS FAILED ✗")
    if success:
        print("PASS: test_cv2_smoke")
