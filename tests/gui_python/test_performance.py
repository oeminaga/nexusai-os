#!/usr/bin/env python3
"""
Test GUI performance metrics (rendering time, memory, etc.)
"""

import sys
import time


class PerformanceMonitor:
    def __init__(self):
        self.metrics = {}

    def start(self, name):
        self.metrics[name] = {"start": time.perf_counter()}

    def end(self, name):
        if name in self.metrics:
            self.metrics[name]["end"] = time.perf_counter()
            self.metrics[name]["duration"] = (
                self.metrics[name]["end"] - self.metrics[name]["start"]
            )

    def get_duration(self, name):
        return self.metrics.get(name, {}).get("duration", 0)


class MockRenderer:
    def __init__(self):
        self.frame_count = 0
        self.render_times = []

    def render_frame(self):
        start = time.perf_counter()
        # Simulate rendering work
        _ = [i ** 2 for i in range(1000)]
        end = time.perf_counter()

        self.frame_count += 1
        self.render_times.append(end - start)
        return end - start

    def get_average_frame_time(self):
        if not self.render_times:
            return 0
        return sum(self.render_times) / len(self.render_times)

    def get_fps(self):
        avg = self.get_average_frame_time()
        return 1.0 / avg if avg > 0 else 0


def test_rendering_speed():
    """Test rendering speed"""
    print("  Testing rendering speed...", end=" ")
    try:
        renderer = MockRenderer()
        monitor = PerformanceMonitor()

        monitor.start("render_10_frames")
        for _ in range(10):
            renderer.render_frame()
        monitor.end("render_10_frames")

        duration = monitor.get_duration("render_10_frames")
        assert duration < 1.0  # Should complete in less than 1 second
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_frame_timing():
    """Test individual frame timing"""
    print("  Testing frame timing...", end=" ")
    try:
        renderer = MockRenderer()

        for _ in range(5):
            renderer.render_frame()

        assert len(renderer.render_times) == 5
        assert all(t > 0 for t in renderer.render_times)
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_average_frame_time():
    """Test average frame time calculation"""
    print("  Testing average frame time...", end=" ")
    try:
        renderer = MockRenderer()

        for _ in range(10):
            renderer.render_frame()

        avg_time = renderer.get_average_frame_time()
        assert avg_time > 0
        assert len(renderer.render_times) == 10
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_fps_calculation():
    """Test FPS calculation"""
    print("  Testing FPS calculation...", end=" ")
    try:
        renderer = MockRenderer()

        for _ in range(20):
            renderer.render_frame()

        fps = renderer.get_fps()
        assert fps > 0
        # Should be reasonable FPS (at least 100 FPS for mock)
        assert fps > 100
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_performance_monitoring():
    """Test performance monitoring system"""
    print("  Testing performance monitoring...", end=" ")
    try:
        monitor = PerformanceMonitor()

        monitor.start("test_operation")
        time.sleep(0.01)  # Sleep for 10ms
        monitor.end("test_operation")

        duration = monitor.get_duration("test_operation")
        assert duration >= 0.01
        assert duration < 0.1  # Should not be too long
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def main():
    print("Performance Tests")
    print("=" * 40)

    tests = [
        test_rendering_speed,
        test_frame_timing,
        test_average_frame_time,
        test_fps_calculation,
        test_performance_monitoring,
    ]

    results = [test() for test in tests]

    print("=" * 40)
    passed = sum(results)
    total = len(results)
    print(f"Results: {passed}/{total} tests passed")

    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
