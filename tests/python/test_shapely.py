"""
test_shapely.py - NexusAI OS shapely geometry module tests
Pure-Python geometry; tests within tolerance expected for 32-bit floats.
"""
import shapely
Point      = shapely.Point
LineString = shapely.LineString
Polygon    = shapely.Polygon
MultiPoint = shapely.MultiPoint
box        = shapely.box

# ── Point ─────────────────────────────────────────────────────────────────────
p1 = Point(0.0, 0.0)
p2 = Point(3.0, 4.0)
assert p1.x == 0.0
assert p1.y == 0.0
assert p2.x == 3.0
assert p2.y == 4.0
assert p1.geom_type == 'Point'
assert not p1.is_empty()

# distance
assert abs(p1.distance(p2) - 5.0) < 0.001

# bounds: (minx, miny, maxx, maxy)
b = p2.bounds
assert b == (3.0, 4.0, 3.0, 4.0)

# within / equals
p3 = Point(0.0, 0.0)
assert p1.equals(p3)

# ── LineString ────────────────────────────────────────────────────────────────
line = LineString([(0, 0), (1, 0), (1, 1)])
assert line.geom_type == 'LineString'
assert not line.is_empty()
assert abs(line.length - 2.0) < 0.001
assert len(line.coords) == 3

bounds_l = line.bounds
assert bounds_l[0] == 0.0 and bounds_l[2] == 1.0

# ── Polygon ───────────────────────────────────────────────────────────────────
# Unit square
sq = Polygon([(0, 0), (1, 0), (1, 1), (0, 1)])
assert sq.geom_type == 'Polygon'
assert abs(sq.area - 1.0)     < 0.001
assert abs(sq.length - 4.0)   < 0.001
assert not sq.is_empty()

# bounds
bsq = sq.bounds
assert bsq == (0.0, 0.0, 1.0, 1.0)

# contains / within
p_in  = Point(0.5, 0.5)
p_out = Point(2.0, 2.0)
assert sq.contains(p_in)
assert not sq.contains(p_out)
assert p_in.within(sq)
assert not p_out.within(sq)

# centroid
c = sq.centroid
assert abs(c.x - 0.5) < 0.001
assert abs(c.y - 0.5) < 0.001

# ── box() helper ──────────────────────────────────────────────────────────────
rect = box(0, 0, 4, 3)
assert abs(rect.area   - 12.0) < 0.001
assert abs(rect.length - 14.0) < 0.001

# ── MultiPoint ────────────────────────────────────────────────────────────────
mp = MultiPoint([Point(0, 0), Point(1, 1), Point(2, 2)])
assert mp.geom_type == 'MultiPoint'
assert len(mp.geoms) == 3
assert not mp.is_empty()

# ── wkt_loads ────────────────────────────────────────────────────────────────
from shapely import wkt_loads
wkt_pt = wkt_loads('POINT (1.5 2.5)')
assert wkt_pt.geom_type == 'Point'
assert abs(wkt_pt.x - 1.5) < 0.001
assert abs(wkt_pt.y - 2.5) < 0.001

# ── mapping / shape ───────────────────────────────────────────────────────────
from shapely import mapping, shape
m = mapping(p2)
assert m['type'] == 'Point'
assert m['coordinates'] == (3.0, 4.0)

s = shape({'type': 'Point', 'coordinates': (1.0, 2.0)})
assert abs(s.x - 1.0) < 0.001

print("PASS: test_shapely")
