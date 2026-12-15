"""
test_classes.py - Classes, inheritance, dunder methods, properties
"""

# Basic class
class Point:
    def __init__(self, x, y):
        self.x = x
        self.y = y

    def distance_sq(self):
        return self.x ** 2 + self.y ** 2

    def __repr__(self):
        return "Point({},{})".format(self.x, self.y)

    def __eq__(self, other):
        return self.x == other.x and self.y == other.y

    def __add__(self, other):
        return Point(self.x + other.x, self.y + other.y)

p1 = Point(3, 4)
assert p1.distance_sq() == 25
assert repr(p1) == "Point(3,4)"
assert p1 == Point(3, 4)
assert p1 + Point(1, 1) == Point(4, 5)

# Inheritance
class ColorPoint(Point):
    def __init__(self, x, y, color):
        super().__init__(x, y)
        self.color = color

    def __repr__(self):
        return "ColorPoint({},{},{})".format(self.x, self.y, self.color)

cp = ColorPoint(1, 2, "red")
assert cp.x == 1
assert cp.y == 2
assert cp.color == "red"
assert cp.distance_sq() == 5   # inherited
assert repr(cp) == "ColorPoint(1,2,red)"
assert isinstance(cp, Point)
assert isinstance(cp, ColorPoint)

# Class method and static method
class Counter:
    _count = 0

    @classmethod
    def increment(cls):
        cls._count += 1

    @staticmethod
    def description():
        return "A counter"

    @classmethod
    def reset(cls):
        cls._count = 0

Counter.increment()
Counter.increment()
Counter.increment()
assert Counter._count == 3
Counter.reset()
assert Counter._count == 0
assert Counter.description() == "A counter"

# __len__ and __getitem__
class Stack:
    def __init__(self):
        self._data = []

    def push(self, item):
        self._data.append(item)

    def pop(self):
        return self._data.pop()

    def __len__(self):
        return len(self._data)

    def __getitem__(self, idx):
        return self._data[idx]

s = Stack()
s.push(10)
s.push(20)
s.push(30)
assert len(s) == 3
assert s[0] == 10
assert s.pop() == 30
assert len(s) == 2

# Multiple inheritance (MicroPython supports it)
class A:
    def method(self):
        return "A"

class B(A):
    def method(self):
        return "B"

class C(A):
    def method(self):
        return "C"

class D(B, C):
    pass

d = D()
assert d.method() == "B"   # MRO: D → B → C → A

print("PASS: test_classes")
