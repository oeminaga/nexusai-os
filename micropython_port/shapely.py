# shapely -- lightweight NexusAI OS stub for MicroPython bare-metal
# Provides: Point, LineString, LinearRing, Polygon,
#           MultiPoint, MultiLineString, MultiPolygon, GeometryCollection
# Constraints: no @property, no set(), no collections, no networking

_babs        = abs
_blen        = len
_brange      = range
_blist       = list
_bfloat      = float
_bstr        = str
_bmin        = min
_bmax        = max
_bsum        = sum
_bisinstance = isinstance

_PI  = 3.141592653589793
_INF = _bfloat('inf')
_NAN = _bfloat('nan')

def _sqrt(x):
    if x < 0.0: return _NAN
    if x == 0.0: return 0.0
    s = _bfloat(x)
    for _ in _brange(60): s = (s + x / s) * 0.5
    return s

def _hypot(dx, dy): return _sqrt(dx * dx + dy * dy)

# ─── Coordinate helpers ───────────────────────────────────────────────────────

def _bbox(coords):
    xs = [c[0] for c in coords]
    ys = [c[1] for c in coords]
    return (_bmin(xs), _bmin(ys), _bmax(xs), _bmax(ys))

def _seg_len(coords):
    total = 0.0
    for i in _brange(1, _blen(coords)):
        total += _hypot(coords[i][0] - coords[i-1][0],
                        coords[i][1] - coords[i-1][1])
    return total

# Shoelace formula for signed area
def _signed_area(coords):
    n = _blen(coords)
    a = 0.0
    for i in _brange(n):
        j = (i + 1) % n
        a += coords[i][0] * coords[j][1]
        a -= coords[j][0] * coords[i][1]
    return a / 2.0

# ─── Base Geometry ────────────────────────────────────────────────────────────

class BaseGeometry:
    geom_type = 'Geometry'
    def __init__(self):
        self._coords = []
    def is_empty(self):      return _blen(self._coords) == 0
    def is_valid(self):      return True
    def is_simple(self):     return True
    def has_z(self):         return False
    def distance(self, other): raise NotImplementedError
    def __bool__(self):      return not self.is_empty()
    def __repr__(self):      return '<{}: {}>'.format(self.geom_type, self.wkt())

# ─── Point ────────────────────────────────────────────────────────────────────

class Point(BaseGeometry):
    geom_type = 'Point'

    def __init__(self, x_or_seq=0.0, y=0.0, z=None):
        if _bisinstance(x_or_seq, (list, tuple)):
            coords = x_or_seq
            self.x  = _bfloat(coords[0])
            self.y  = _bfloat(coords[1])
            self.z  = _bfloat(coords[2]) if _blen(coords) > 2 else None
        else:
            self.x = _bfloat(x_or_seq)
            self.y = _bfloat(y)
            self.z = _bfloat(z) if z is not None else None
        self._coords = [(self.x, self.y)]
        self.coords  = self._coords
        self.bounds  = (self.x, self.y, self.x, self.y)

    def xy(self):        return ([self.x], [self.y])
    def is_empty(self):  return False

    def distance(self, other):
        if _bisinstance(other, Point):
            return _hypot(self.x - other.x, self.y - other.y)
        return other.distance(self)

    def buffer(self, radius, resolution=16):
        angle_step = 2 * _PI / resolution
        coords = [
            (self.x + radius * _cos_approx(i * angle_step),
             self.y + radius * _sin_approx(i * angle_step))
            for i in _brange(resolution)
        ]
        coords.append(coords[0])
        return Polygon(coords)

    def within(self, geom):        return geom.contains(self)
    def intersects(self, other):   return self.distance(other) == 0.0
    def equals(self, other):
        return (_bisinstance(other, Point) and
                self.x == other.x and self.y == other.y)

    def wkt(self):
        return 'POINT ({} {})'.format(self.x, self.y)


def _sin_approx(x):
    x = x % (2 * _PI)
    if x > _PI: x -= 2 * _PI
    s, t = x, x; x2 = -x * x
    for n in _brange(1, 12):
        t *= x2 / ((2*n) * (2*n+1)); s += t
    return s

def _cos_approx(x):
    return _sin_approx(x + _PI / 2)


# ─── LineString ───────────────────────────────────────────────────────────────

class LineString(BaseGeometry):
    geom_type = 'LineString'

    def __init__(self, coordinates=None):
        self._coords = [(c[0], c[1]) for c in (coordinates or [])]
        self.coords  = self._coords
        self.bounds  = _bbox(self._coords) if self._coords else (0, 0, 0, 0)
        self.length  = _seg_len(self._coords)

    def xy(self):
        return ([c[0] for c in self._coords], [c[1] for c in self._coords])
    def bounds(self):   return _bbox(self._coords) if self._coords else (0,0,0,0)
    def length(self):   return _seg_len(self._coords)
    def is_closed(self):
        return (_blen(self._coords) >= 2 and
                self._coords[0] == self._coords[-1])
    def is_ring(self):  return self.is_closed() and _blen(self._coords) >= 4

    def distance(self, other):
        if _bisinstance(other, Point):
            mn = _INF
            for i in _brange(1, _blen(self._coords)):
                mn = _bmin(mn, _pt_seg_dist(other.x, other.y,
                                            self._coords[i-1], self._coords[i]))
            return mn
        return _NAN

    def interpolate(self, dist, normalized=False):
        L = self.length
        if normalized: dist *= L
        dist = _bmin(_bmax(dist, 0.0), L)
        acc = 0.0
        for i in _brange(1, _blen(self._coords)):
            seg = _hypot(self._coords[i][0] - self._coords[i-1][0],
                         self._coords[i][1] - self._coords[i-1][1])
            if acc + seg >= dist:
                t = (dist - acc) / seg if seg else 0.0
                x = self._coords[i-1][0] + t * (self._coords[i][0] - self._coords[i-1][0])
                y = self._coords[i-1][1] + t * (self._coords[i][1] - self._coords[i-1][1])
                return Point(x, y)
            acc += seg
        return Point(*self._coords[-1])

    def wkt(self):
        pts = ', '.join('{} {}'.format(c[0], c[1]) for c in self._coords)
        return 'LINESTRING ({})'.format(pts)


def _pt_seg_dist(px, py, a, b):
    """Distance from point (px,py) to segment (a, b)."""
    ax, ay = a; bx, by = b
    dx, dy = bx - ax, by - ay
    if dx == 0.0 and dy == 0.0:
        return _hypot(px - ax, py - ay)
    t = ((px - ax) * dx + (py - ay) * dy) / (dx*dx + dy*dy)
    t = _bmin(_bmax(t, 0.0), 1.0)
    nx, ny = ax + t * dx, ay + t * dy
    return _hypot(px - nx, py - ny)


# ─── LinearRing ───────────────────────────────────────────────────────────────

class LinearRing(LineString):
    geom_type = 'LinearRing'

    def __init__(self, coordinates=None):
        coords = [(c[0], c[1]) for c in (coordinates or [])]
        if coords and coords[0] != coords[-1]:
            coords.append(coords[0])
        self._coords = coords
        self.coords  = self._coords
        self.bounds  = _bbox(self._coords) if self._coords else (0, 0, 0, 0)
        self.length  = _seg_len(self._coords)

    def is_closed(self):  return True
    def area(self):       return _babs(_signed_area(self._coords[:-1]))
    def is_ccw(self):     return _signed_area(self._coords[:-1]) > 0


# ─── Polygon ─────────────────────────────────────────────────────────────────

class Polygon(BaseGeometry):
    geom_type = 'Polygon'

    def __init__(self, shell=None, holes=None):
        shell = _blist(shell or [])
        if shell and shell[0] != shell[-1]: shell.append(shell[0])
        self.exterior  = LinearRing(shell)
        self.interiors = [LinearRing(h) for h in (holes or [])]
        self._coords   = self.exterior._coords
        ext_c = self.exterior._coords[:-1] if self.exterior._coords else []
        self.area = _babs(_signed_area(ext_c)) - _bsum(
            _babs(_signed_area(h._coords[:-1])) for h in self.interiors)
        self.length   = self.exterior.length
        self.bounds   = _bbox(self.exterior._coords) if self.exterior._coords else (0, 0, 0, 0)
        n = _blen(ext_c)
        self.centroid = (Point(_bsum(p[0] for p in ext_c) / n,
                               _bsum(p[1] for p in ext_c) / n)
                         if n else Point(0, 0))

    def perimeter(self):    return self.exterior.length

    def contains(self, other):
        if _bisinstance(other, Point):
            return _point_in_polygon(other.x, other.y, self.exterior._coords)
        return False

    def within(self, other):
        return _bisinstance(other, Polygon) and other.contains(self.centroid)

    def intersects(self, other):
        if _bisinstance(other, Polygon):
            return self.bounds[0] <= other.bounds[2] and \
                   other.bounds[0] <= self.bounds[2] and \
                   self.bounds[1] <= other.bounds[3] and \
                   other.bounds[1] <= self.bounds[3]
        return False

    def buffer(self, dist):
        """Dilate by dist (approximate via bounding box expansion)."""
        mn_x, mn_y, mx_x, mx_y = self.bounds
        return Polygon([
            (mn_x - dist, mn_y - dist),
            (mx_x + dist, mn_y - dist),
            (mx_x + dist, mx_y + dist),
            (mn_x - dist, mx_y + dist),
        ])

    def wkt(self):
        def ring_wkt(r):
            return '(' + ', '.join('{} {}'.format(c[0], c[1])
                                   for c in r._coords) + ')'
        rings = ring_wkt(self.exterior)
        for h in self.interiors: rings += ', ' + ring_wkt(h)
        return 'POLYGON ({})'.format(rings)


def _point_in_polygon(px, py, ring):
    """Ray-casting point-in-polygon test."""
    n = _blen(ring); inside = False
    j = n - 1
    for i in _brange(n):
        xi, yi = ring[i]; xj, yj = ring[j]
        if ((yi > py) != (yj > py)) and \
           (px < (xj - xi) * (py - yi) / (yj - yi) + xi):
            inside = not inside
        j = i
    return inside


# ─── Multi-geometries ─────────────────────────────────────────────────────────

class MultiPoint(BaseGeometry):
    geom_type = 'MultiPoint'
    def __init__(self, points=None):
        self.geoms = [p if _bisinstance(p, Point) else Point(*p)
                      for p in (points or [])]
        self._coords = [g._coords[0] for g in self.geoms]
    def bounds(self):   return _bbox(self._coords) if self._coords else (0,0,0,0)
    def wkt(self):
        pts = ', '.join('{} {}'.format(c[0], c[1]) for c in self._coords)
        return 'MULTIPOINT ({})'.format(pts)


class MultiLineString(BaseGeometry):
    geom_type = 'MultiLineString'
    def __init__(self, lines=None):
        self.geoms = [l if _bisinstance(l, LineString) else LineString(l)
                      for l in (lines or [])]
        self._coords = [c for g in self.geoms for c in g._coords]
    def length(self):   return _bsum(g.length() for g in self.geoms)
    def bounds(self):   return _bbox(self._coords) if self._coords else (0,0,0,0)
    def wkt(self):
        parts = ', '.join(
            '(' + ', '.join('{} {}'.format(c[0], c[1]) for c in g.coords) + ')'
            for g in self.geoms)
        return 'MULTILINESTRING ({})'.format(parts)


class MultiPolygon(BaseGeometry):
    geom_type = 'MultiPolygon'
    def __init__(self, polys=None):
        self.geoms = [p if _bisinstance(p, Polygon) else Polygon(p)
                      for p in (polys or [])]
        self._coords = [c for g in self.geoms for c in g._coords]
    def area(self):     return _bsum(g.area() for g in self.geoms)
    def bounds(self):   return _bbox(self._coords) if self._coords else (0,0,0,0)
    def wkt(self):
        parts = ', '.join(g.wkt()[8:] for g in self.geoms)  # strip 'POLYGON '
        return 'MULTIPOLYGON ({})'.format(parts)


class GeometryCollection(BaseGeometry):
    geom_type = 'GeometryCollection'
    def __init__(self, geoms=None):
        self.geoms   = _blist(geoms or [])
        self._coords = [c for g in self.geoms for c in g._coords]
    def wkt(self):
        parts = ', '.join(g.wkt() for g in self.geoms)
        return 'GEOMETRYCOLLECTION ({})'.format(parts)


# ─── Constructive operations ──────────────────────────────────────────────────

def box(minx, miny, maxx, maxy, ccw=True):
    if ccw:
        return Polygon([(minx, miny), (maxx, miny),
                        (maxx, maxy), (minx, maxy)])
    return Polygon([(minx, miny), (minx, maxy),
                    (maxx, maxy), (maxx, miny)])

def mapping(geom):
    """GeoJSON-style dict representation."""
    if _bisinstance(geom, Point):
        return {'type': 'Point', 'coordinates': (geom.x, geom.y)}
    if _bisinstance(geom, Polygon):
        rings = [geom.exterior._coords] + [h._coords for h in geom.interiors]
        return {'type': 'Polygon', 'coordinates': rings}
    if _bisinstance(geom, LineString):
        return {'type': 'LineString', 'coordinates': geom._coords}
    return {'type': geom.geom_type, 'coordinates': []}

def shape(d):
    """Convert GeoJSON-style dict to geometry."""
    t = d.get('type', '')
    c = d.get('coordinates', [])
    if t == 'Point':        return Point(c[0], c[1])
    if t == 'LineString':   return LineString(c)
    if t == 'Polygon':
        shell = c[0] if c else []
        holes = c[1:] if _blen(c) > 1 else []
        return Polygon(shell, holes)
    if t == 'MultiPoint':   return MultiPoint(c)
    if t == 'MultiLineString': return MultiLineString(c)
    if t == 'MultiPolygon':
        return MultiPolygon([Polygon(p[0], p[1:]) for p in c])
    return GeometryCollection()

def wkt_loads(text):
    """Parse a simple WKT string into a geometry."""
    text = text.strip()
    if text.startswith('POINT'):
        inner = text[text.index('(')+1:text.rindex(')')]
        parts = inner.strip().split()
        return Point(_bfloat(parts[0]), _bfloat(parts[1]))
    if text.startswith('LINESTRING'):
        inner = text[text.index('(')+1:text.rindex(')')]
        coords = [tuple(_bfloat(v) for v in p.strip().split())
                  for p in inner.split(',')]
        return LineString(coords)
    if text.startswith('POLYGON'):
        # Very basic: single outer ring only
        s = text[text.index('(')+1:text.rindex(')')]
        ring_str = s[s.index('(')+1:s.rindex(')')]
        coords = [tuple(_bfloat(v) for v in p.strip().split())
                  for p in ring_str.split(',')]
        return Polygon(coords)
    raise ValueError('Unsupported WKT: ' + text[:40])

# Alias for common import pattern: from shapely import wkt; wkt.loads(...)
class _WktNs:
    loads = staticmethod(wkt_loads)
wkt = _WktNs()

# geometry sub-namespace: from shapely.geometry import ...
class _Geometry:
    Point              = Point
    LineString         = LineString
    LinearRing         = LinearRing
    Polygon            = Polygon
    MultiPoint         = MultiPoint
    MultiLineString    = MultiLineString
    MultiPolygon       = MultiPolygon
    GeometryCollection = GeometryCollection
    box                = staticmethod(box)
    mapping            = staticmethod(mapping)
    shape              = staticmethod(shape)

geometry = _Geometry()
