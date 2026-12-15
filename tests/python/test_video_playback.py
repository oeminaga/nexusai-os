#!/usr/bin/env python3
"""
test_video_playback.py — Example script demonstrating video playback with cv2

This script shows how to play videos from Python on NexusAI OS using the
OpenCV-compatible cv2 module.

Usage examples:

1. Play MJPEG video file:
   >>> import cv2
   >>> cap = cv2.VideoCapture("/path/to/video.mjpeg")
   >>> while cap.isOpened():
   ...     ret, frame = cap.read()
   ...     if not ret:
   ...         break
   ...     cv2.imshow("Video", frame)
   >>> cap.release()

2. Capture from camera:
   >>> import cv2
   >>> cap = cv2.VideoCapture(0, width=640, height=480, fps=30)
   >>> ret, frame = cap.read()
   >>> if ret:
   ...     cv2.imshow("Camera", frame)
   >>> cap.release()

3. Play embedded test video:
   >>> import cv2
   >>> cap = cv2.VideoCapture("/assets/video_test.mjpeg")
   >>> frame_count = int(cap.get(cv2.CAP_PROP_FRAME_COUNT))
   >>> print(f"Video has {frame_count} frames")
   >>> while True:
   ...     ret, frame = cap.read()
   ...     if not ret:
   ...         cap.set(cv2.CAP_PROP_POS_FRAMES, 0)  # loop
   ...         continue
   ...     w = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
   ...     h = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
   ...     cv2.imshow("Loop", frame, w, h)
   >>> cap.release()
"""

cv2 = __import__('cv2')

try:
    _camera = __import__('_camera')
    HAS_CAMERA = True
except ImportError:
    HAS_CAMERA = False


def _assert(condition, message):
    if not condition:
        raise AssertionError(message)

def play_video_file(path):
    """Play a video file in a loop."""
    print(f"Opening video: {path}")

    cap = cv2.VideoCapture(path)
    if not cap.isOpened():
        print(f"ERROR: Could not open video file: {path}")
        return

    # Get video properties
    width = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
    height = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
    fps = int(cap.get(cv2.CAP_PROP_FPS))
    frame_count = int(cap.get(cv2.CAP_PROP_FRAME_COUNT))

    print(f"Video properties: {width}x{height} @ {fps} fps, {frame_count} frames")

    # Play video in loop
    frame_idx = 0
    while True:
        ret, frame = cap.read()
        if not ret:
            # End of video, seek back to start
            print(f"End of video reached, looping...")
            cap.set(cv2.CAP_PROP_POS_FRAMES, 0)
            frame_idx = 0
            continue

        # Display frame
        cv2.imshow("Video Player", frame, width, height)
        frame_idx += 1

        # Optional: add delay between frames
        # (In production, use a timer to match fps)

    cap.release()
    print("Video playback finished")


def capture_from_camera(device_id=0, width=640, height=480, fps=30):
    """Capture a single frame from camera and display it."""
    print(f"Opening camera {device_id} at {width}x{height} @ {fps} fps")

    cap = cv2.VideoCapture(device_id, width=width, height=height, fps=fps)
    if not cap.isOpened():
        print(f"ERROR: Could not open camera {device_id}")
        return

    print("Capturing frame...")
    ret, frame = cap.read()

    if ret:
        w = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
        h = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
        print(f"Captured frame: {w}x{h}, {len(frame)} bytes")
        cv2.imshow("Camera", frame, w, h)
    else:
        print("ERROR: Frame capture failed")

    cap.release()
    print("Camera released")


def run_smoke_tests():
    cap = cv2.VideoCapture(0, width=320, height=240, fps=30)
    if HAS_CAMERA:
        _assert(cap.isOpened(), "camera source should auto-open")

        ret, frame = cap.read()
        _assert(ret, "camera read should succeed")
        _assert(isinstance(frame, bytes), "camera frame should be bytes")
        _assert(len(frame) == 320 * 240 * 3, "camera frame size mismatch")

        width = int(cap.get(cv2.CAP_PROP_FRAME_WIDTH))
        height = int(cap.get(cv2.CAP_PROP_FRAME_HEIGHT))
        fps = int(cap.get(cv2.CAP_PROP_FPS))
        _assert(width == 320, "camera width mismatch")
        _assert(height == 240, "camera height mismatch")
        _assert(fps == 30, "camera fps mismatch")

        cv2.imshow("Camera", frame, width, height)
    else:
        _assert(not cap.isOpened(), "host-tier runtime should leave camera closed without _camera")

    cap.release()
    _assert(not cap.isOpened(), "camera should be released")

    missing = cv2.VideoCapture("/nonexistent.mjpeg")
    _assert(not missing.isOpened(), "missing file should not appear opened")
    missing.release()

    print("PASS: test_video_playback")


if __name__ == "__main__":
    run_smoke_tests()
