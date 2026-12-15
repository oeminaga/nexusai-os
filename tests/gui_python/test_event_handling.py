#!/usr/bin/env python3
"""
Test event handling in GUI system.
"""

import sys


class MockEventDispatcher:
    def __init__(self):
        self.handlers = {}
        self.events = []

    def subscribe(self, event_type, handler):
        if event_type not in self.handlers:
            self.handlers[event_type] = []
        self.handlers[event_type].append(handler)

    def dispatch(self, event_type, data=None):
        self.events.append((event_type, data))
        if event_type in self.handlers:
            for handler in self.handlers[event_type]:
                handler(data)

    def get_events(self):
        return self.events.copy()


class MockButton:
    def __init__(self):
        self.dispatcher = MockEventDispatcher()
        self.click_count = 0

    def on_click(self, handler):
        self.dispatcher.subscribe("click", handler)

    def click(self):
        self.click_count += 1
        self.dispatcher.dispatch("click", {"count": self.click_count})


def test_event_subscription():
    """Test event subscription"""
    print("  Testing event subscription...", end=" ")
    try:
        dispatcher = MockEventDispatcher()
        handler_called = [False]

        def handler(data):
            handler_called[0] = True

        dispatcher.subscribe("test_event", handler)
        assert "test_event" in dispatcher.handlers
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_event_dispatch():
    """Test event dispatch"""
    print("  Testing event dispatch...", end=" ")
    try:
        dispatcher = MockEventDispatcher()
        dispatcher.dispatch("test_event", {"value": 42})

        events = dispatcher.get_events()
        assert len(events) == 1
        assert events[0][0] == "test_event"
        assert events[0][1]["value"] == 42
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_event_handler_execution():
    """Test event handler execution"""
    print("  Testing event handler execution...", end=" ")
    try:
        dispatcher = MockEventDispatcher()
        results = []

        def handler(data):
            results.append(data)

        dispatcher.subscribe("test", handler)
        dispatcher.dispatch("test", {"msg": "hello"})

        assert len(results) == 1
        assert results[0]["msg"] == "hello"
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_button_click_event():
    """Test button click event"""
    print("  Testing button click event...", end=" ")
    try:
        button = MockButton()
        click_results = []

        def on_click(data):
            click_results.append(data)

        button.on_click(on_click)
        button.click()
        button.click()

        assert len(click_results) == 2
        assert click_results[0]["count"] == 1
        assert click_results[1]["count"] == 2
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_multiple_handlers():
    """Test multiple event handlers"""
    print("  Testing multiple handlers...", end=" ")
    try:
        dispatcher = MockEventDispatcher()
        results = []

        def handler1(data):
            results.append("handler1")

        def handler2(data):
            results.append("handler2")

        dispatcher.subscribe("test", handler1)
        dispatcher.subscribe("test", handler2)
        dispatcher.dispatch("test", {})

        assert len(results) == 2
        assert "handler1" in results
        assert "handler2" in results
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def main():
    print("Event Handling Tests")
    print("=" * 40)

    tests = [
        test_event_subscription,
        test_event_dispatch,
        test_event_handler_execution,
        test_button_click_event,
        test_multiple_handlers,
    ]

    results = [test() for test in tests]

    print("=" * 40)
    passed = sum(results)
    total = len(results)
    print(f"Results: {passed}/{total} tests passed")

    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
