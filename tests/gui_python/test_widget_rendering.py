#!/usr/bin/env python3
"""
Test widget rendering and display functionality.
"""

import sys


class MockWidget:
    def __init__(self, widget_type="button", label="Widget"):
        self.widget_type = widget_type
        self.label = label
        self.visible = True
        self.enabled = True
        self.x = 0
        self.y = 0
        self.width = 100
        self.height = 30

    def render(self):
        """Render the widget"""
        if self.visible and self.enabled:
            return f"<{self.widget_type} at ({self.x}, {self.y})>"
        return None

    def set_position(self, x, y):
        self.x = x
        self.y = y

    def set_size(self, width, height):
        self.width = width
        self.height = height


class MockContainer:
    def __init__(self):
        self.widgets = []

    def add_widget(self, widget):
        self.widgets.append(widget)

    def render_all(self):
        return [w.render() for w in self.widgets if w.render() is not None]


def test_button_widget():
    """Test button widget rendering"""
    print("  Testing button widget...", end=" ")
    try:
        button = MockWidget("button", "Click Me")
        assert button.widget_type == "button"
        assert button.label == "Click Me"
        assert button.visible
        render_output = button.render()
        assert render_output is not None
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_label_widget():
    """Test label widget rendering"""
    print("  Testing label widget...", end=" ")
    try:
        label = MockWidget("label", "Hello World")
        assert label.widget_type == "label"
        render_output = label.render()
        assert render_output is not None
        assert "label" in render_output
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_widget_positioning():
    """Test widget position management"""
    print("  Testing widget positioning...", end=" ")
    try:
        widget = MockWidget()
        assert widget.x == 0
        assert widget.y == 0
        widget.set_position(100, 200)
        assert widget.x == 100
        assert widget.y == 200
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_widget_sizing():
    """Test widget size management"""
    print("  Testing widget sizing...", end=" ")
    try:
        widget = MockWidget()
        assert widget.width == 100
        assert widget.height == 30
        widget.set_size(200, 50)
        assert widget.width == 200
        assert widget.height == 50
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def test_container_rendering():
    """Test container widget rendering"""
    print("  Testing container rendering...", end=" ")
    try:
        container = MockContainer()
        btn1 = MockWidget("button", "Button 1")
        btn2 = MockWidget("button", "Button 2")
        container.add_widget(btn1)
        container.add_widget(btn2)

        rendered = container.render_all()
        assert len(rendered) == 2
        assert all(r is not None for r in rendered)
        print("✓")
        return True
    except Exception as e:
        print(f"✗ ({e})")
        return False


def main():
    print("Widget Rendering Tests")
    print("=" * 40)

    tests = [
        test_button_widget,
        test_label_widget,
        test_widget_positioning,
        test_widget_sizing,
        test_container_rendering,
    ]

    results = [test() for test in tests]

    print("=" * 40)
    passed = sum(results)
    total = len(results)
    print(f"Results: {passed}/{total} tests passed")

    return 0 if all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
