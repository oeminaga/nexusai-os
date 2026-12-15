#!/usr/bin/env python3
"""
Test resource cleanup and memory management.
"""

import sys


class MockResource:
    instances = 0

    def __init__(self, name):
        self.name = name
        self.is_cleaned = False
        MockResource.instances += 1

    def cleanup(self):
        self.is_cleaned = True
        MockResource.instances -= 1

    def __del__(self):
        if not self.is_cleaned:
            self.cleanup()


class MockResourceManager:
    def __init__(self):
        self.resources = []

    def create_resource(self, name):
        res = MockResource(name)
        self.resources.append(res)
        return res

    def cleanup_all(self):
        for res in self.resources:
            res.cleanup()
        self.resources.clear()

    def cleanup_resource(self, resource):
        if resource in self.resources:
            resource.cleanup()
            self.resources.remove(resource)


def test_resource_creation():
    """Test resource creation"""
    print("  Testing resource creation...", end=" ")
    try:
        manager = MockResourceManager()
        initial_count = MockResource.instances

        res = manager.create_resource("test_resource")
        assert res.name == "test_resource"
        assert not res.is_cleaned
        assert MockResource.instances == initial_count + 1

        manager.cleanup_all()
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_resource_cleanup():
    """Test resource cleanup"""
    print("  Testing resource cleanup...", end=" ")
    try:
        manager = MockResourceManager()
        res = manager.create_resource("test")

        assert not res.is_cleaned
        manager.cleanup_resource(res)
        assert res.is_cleaned

        manager.cleanup_all()
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_cleanup_all():
    """Test cleanup all resources"""
    print("  Testing cleanup all...", end=" ")
    try:
        manager = MockResourceManager()
        res1 = manager.create_resource("res1")
        res2 = manager.create_resource("res2")
        res3 = manager.create_resource("res3")

        assert not res1.is_cleaned
        assert not res2.is_cleaned
        assert not res3.is_cleaned

        manager.cleanup_all()

        assert res1.is_cleaned
        assert res2.is_cleaned
        assert res3.is_cleaned
        assert len(manager.resources) == 0
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_multiple_managers():
    """Test multiple resource managers"""
    print("  Testing multiple managers...", end=" ")
    try:
        manager1 = MockResourceManager()
        manager2 = MockResourceManager()

        res1 = manager1.create_resource("manager1_res")
        res2 = manager2.create_resource("manager2_res")

        manager1.cleanup_all()
        assert res1.is_cleaned
        assert not res2.is_cleaned

        manager2.cleanup_all()
        assert res2.is_cleaned
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_resource_reference_counting():
    """Test resource reference counting"""
    print("  Testing reference counting...", end=" ")
    try:
        manager = MockResourceManager()
        initial_count = MockResource.instances

        res1 = manager.create_resource("res1")
        res2 = manager.create_resource("res2")
        assert MockResource.instances == initial_count + 2

        manager.cleanup_resource(res1)
        assert MockResource.instances == initial_count + 1

        manager.cleanup_resource(res2)
        assert MockResource.instances == initial_count
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def main():
    print("Resource Cleanup Tests")
    print("=" * 40)

    tests = [
        test_resource_creation,
        test_resource_cleanup,
        test_cleanup_all,
        test_multiple_managers,
        test_resource_reference_counting,
    ]

    results = [test() for test in tests]

    print("=" * 40)
    passed = sum(results)
    total = len(results)
    print(f"Results: {passed}/{total} tests passed")

    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
