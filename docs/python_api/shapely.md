# `shapely` — 2D computational geometry (pure-Python stub of Shapely)

- **Source:** `micropython_port/shapely.py`
- **Import:** `import shapely`
- **Native FFI:** none — pure Python (no `_xyz` kernel module)
- **Category:** Scientific & ML

## Overview

A lightweight, self-contained reimplementation of a subset of the CPython
Shapely API for the sandboxed MicroPython VM. It provides 2D geometry types
(`Point`, `LineString`, `LinearRing`, `Polygon`, the three `Multi*` types,
and `GeometryCollection`), simple measurement/distance/predicates, WKT
output and a minimal WKT parser, and GeoJSON-style `mapping`/`shape`
conversion. All math (sqrt, sin/cos via Taylor series, shoelace area,
ray-casting point-in-polygon) is implemented inline in pure Python; there
is no GEOS/GEOS-backed kernel service behind it. Written under MicroPython
constraints: no `@property`, no `set()`, no `collections`, no networking.

## Constants and module variables

| Name | Value / Type | Meaning |
|---|---|---|
| `_PI` (private) | `3.141592653589793` | π constant used by trig approximations and `Point.buffer` |
| `wkt` | `_WktNs` instance | Namespace object with `loads` (alias of `wkt_loads`); supports `from shapely import wkt; wkt.loads(...)` |
| `geometry` | `_Geometry` instance | Namespace re-exporting all geometry classes plus `box`, `mapping`, `shape`; supports `from shapely.geometry import ...` |

No public module-level numeric constants.

## Functions

### `box(minx, miny, maxx, maxy, ccw=True)`
- **Signature:** `box(minx, miny, maxx, maxy, ccw=True)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `minx` | float | — | Minimum X of the rectangle |
  | `miny` | float | — | Minimum Y of the rectangle |
  | `maxx` | float | — | Maximum X of the rectangle |
  | `maxy` | float | — | Maximum Y of the rectangle |
  | `ccw` | bool | `True` | Vertex order: `True` = counter-clockwise shell, `False` = clockwise |
- **Returns:** `Polygon` covering the axis-aligned rectangle. The `Polygon` constructor auto-closes the ring.
- **Errors:** none.

### `mapping(geom)`
- **Signature:** `mapping(geom)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `geom` | BaseGeometry | — | Geometry to convert |
- **Returns:** GeoJSON-style `dict` with `type` and `coordinates` keys: `(x, y)` tuple for `Point`, ring list of coordinate tuples for `Polygon` (exterior first, then holes), coordinate list for `LineString`. Any other type falls through to `{'type': geom.geom_type, 'coordinates': []}`.
- **Errors:** none; unmatched types produce an empty-coordinates dict rather than raising.

### `shape(d)`
- **Signature:** `shape(d)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `d` | dict | — | GeoJSON-style dict with `type` and `coordinates` keys |
- **Returns:** Geometry of the matching type for `Point`, `LineString`, `Polygon` (first ring = shell, remaining = holes), `MultiPoint`, `MultiLineString`, `MultiPolygon`. Unknown/missing `type` returns an empty `GeometryCollection`.
- **Errors:** none for unknown types; malformed coordinate payloads propagate exceptions from the constructors.

### `wkt_loads(text)`
- **Signature:** `wkt_loads(text)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `text` | str | — | WKT string (`POINT`, `LINESTRING`, or `POLYGON`) |
- **Returns:** `Point`, `LineString`, or `Polygon` parsed from the string. `POLYGON` parsing is very basic: outer ring only; holes are ignored.
- **Errors:** `ValueError('Unsupported WKT: ...')` for any geometry type other than the three supported.
- Exposed as `wkt.loads` via the `wkt` namespace object.

## Classes

### `BaseGeometry`
Base class for all geometry types. Not typically instantiated directly.

- **Constructor:** `__init__(self)` — no parameters; initializes `self._coords = []`.
- Public methods:

#### `is_empty()`
- **Signature:** `is_empty()`
- **Parameters:** none
- **Returns:** `bool` — `True` when `self._coords` has zero entries.
- **Errors:** none.

#### `is_valid()`
- **Signature:** `is_valid()`
- **Parameters:** none
- **Returns:** `bool` — always `True` (no real validity checking; diverges from GEOS-backed Shapely).
- **Errors:** none.

#### `is_simple()`
- **Signature:** `is_simple()`
- **Parameters:** none
- **Returns:** `bool` — always `True`.
- **Errors:** none.

#### `has_z()`
- **Signature:** `has_z()`
- **Parameters:** none
- **Returns:** `bool` — always `False` (2D-only module).
- **Errors:** none.

#### `distance(other)`
- **Signature:** `distance(other)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `other` | BaseGeometry | — | Geometry to measure against |
- **Returns:** — **STUB**: raises `NotImplementedError` on the base class; overridden by `Point` and `LineString`.
- **Errors:** `NotImplementedError`.

- Also defines `__bool__` (truthy = non-empty) and `__repr__` (format `'<geom_type: wkt()>'`). Class attribute `geom_type = 'Geometry'`.

### `Point(BaseGeometry)`
2D (optionally 3D-coordinate-holding) point.

- **Constructor:** `__init__(self, x_or_seq=0.0, y=0.0, z=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `x_or_seq` | float / list / tuple | `0.0` | X coordinate, or a `[x, y]` / `[x, y, z]` sequence |
  | `y` | float | `0.0` | Y coordinate (used when `x_or_seq` is a scalar) |
  | `z` | float / None | `None` | Optional Z coordinate; ignored by all 2D math |

- **Returns:** new `Point`. Sets instance attributes `x`, `y`, `z`, `coords` (list with one `(x, y)` tuple), and `bounds` (degenerate bbox `(x, y, x, y)`).
- **Errors:** none; coordinates are coerced with `float()`.

#### `xy()`
- **Signature:** `xy()`
- **Parameters:** none
- **Returns:** tuple of two single-element lists `([x], [y])`.
- **Errors:** none.

#### `is_empty()`
- **Signature:** `is_empty()`
- **Parameters:** none
- **Returns:** `bool` — always `False` for a constructed `Point`.
- **Errors:** none.

#### `distance(other)`
- **Signature:** `distance(other)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `other` | Point / BaseGeometry | — | Target geometry |
- **Returns:** `float` — Euclidean distance for a `Point`; otherwise delegates to `other.distance(self)`.
- **Errors:** `NotImplementedError` if `other`'s class does not implement `distance`.

#### `buffer(radius, resolution=16)`
- **Signature:** `buffer(radius, resolution=16)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `radius` | float | — | Approximation radius of the buffer circle |
  | `resolution` | int | `16` | Number of vertices on the approximated circle |
- **Returns:** `Polygon` approximating the circular buffer; vertices computed with Taylor-series sin/cos approximations.
- **Errors:** none. Note: not a true GEOS buffer — just a regular polygon.

#### `within(geom)`
- **Signature:** `within(geom)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `geom` | BaseGeometry | — | Container geometry |
- **Returns:** `bool` — delegates to `geom.contains(self)`; `False`-inducing for containers without `contains`.
- **Errors:** `AttributeError` if `geom` has no `contains`.

#### `intersects(other)`
- **Signature:** `intersects(other)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `other` | BaseGeometry | — | Other geometry |
- **Returns:** `bool` — `True` when `distance(other) == 0.0`.
- **Errors:** none.

#### `equals(other)`
- **Signature:** `equals(other)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `other` | BaseGeometry | — | Other geometry |
- **Returns:** `bool` — `True` only if `other` is a `Point` with identical `x` and `y`. Z is not compared.
- **Errors:** none.

#### `wkt()`
- **Signature:** `wkt()`
- **Parameters:** none
- **Returns:** `str` — e.g. `'POINT (1.0 2.0)'`.
- **Errors:** none.

### `LineString(BaseGeometry)`
Ordered sequence of 2D vertices.

- **Constructor:** `__init__(self, coordinates=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `coordinates` | list / None | `None` | Iterable of `(x, y)` coordinate pairs |

- **Returns:** new `LineString`. Sets instance attributes `coords`, `bounds` (`(0, 0, 0, 0)` when empty), and `length` (total segment length).
- **Errors:** none.

#### `xy()`
- **Signature:** `xy()`
- **Parameters:** none
- **Returns:** tuple of two lists — all X values and all Y values.
- **Errors:** none.

#### `bounds()`
- **Signature:** `bounds()`
- **Parameters:** none
- **Returns:** `(min_x, min_y, max_x, max_y)` tuple, or `(0, 0, 0, 0)` when empty.
- **Errors:** none.
- Note: dead code in practice — `__init__` sets `self.bounds` as an instance attribute (tuple), which shadows this method; use the attribute form `line.bounds`.

#### `length()`
- **Signature:** `length()`
- **Parameters:** none
- **Returns:** `float` — sum of Euclidean segment lengths.
- **Errors:** none.
- Note: same shadowing as `bounds()` — `__init__` sets `self.length` (float), so call-sites must use the attribute `line.length`.

#### `is_closed()`
- **Signature:** `is_closed()`
- **Parameters:** none
- **Returns:** `bool` — `True` when there are ≥ 2 coordinates and first equals last.
- **Errors:** none.

#### `is_ring()`
- **Signature:** `is_ring()`
- **Parameters:** none
- **Returns:** `bool` — `True` when closed and there are ≥ 4 coordinates.
- **Errors:** none.

#### `distance(other)`
- **Signature:** `distance(other)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `other` | Point | — | Point to measure to |
- **Returns:** `float` — minimum point-to-segment distance over all segments for a `Point`; `float('nan')` for any other geometry type (partial implementation).
- **Errors:** none; returns NaN rather than raising for non-Point inputs.

#### `interpolate(dist, normalized=False)`
- **Signature:** `interpolate(dist, normalized=False)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `dist` | float | — | Distance along the line; clamped to `[0, length]` |
  | `normalized` | bool | `False` | When `True`, `dist` is a fraction of total length in `[0, 1]` |
- **Returns:** `Point` at the given arc length along the line (linear interpolation within the hit segment; last vertex if distance ≥ length).
- **Errors:** none.

#### `wkt()`
- **Signature:** `wkt()`
- **Parameters:** none
- **Returns:** `str` — e.g. `'LINESTRING (0 0, 1 1)'`.
- **Errors:** none.

### `LinearRing(LineString)`
Closed line string; the constructor auto-appends the first coordinate if the ring is not already closed.

- **Constructor:** `__init__(self, coordinates=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `coordinates` | list / None | `None` | Iterable of `(x, y)` pairs; auto-closed |

- **Returns:** new `LinearRing` with `coords`, `bounds`, `length` attributes set.
- **Errors:** none.

#### `is_closed()`
- **Signature:** `is_closed()`
- **Parameters:** none
- **Returns:** `bool` — always `True`.
- **Errors:** none.

#### `area()`
- **Signature:** `area()`
- **Parameters:** none
- **Returns:** `float` — absolute shoelace area enclosed by the ring.
- **Errors:** none.

#### `is_ccw()`
- **Signature:** `is_ccw()`
- **Parameters:** none
- **Returns:** `bool` — `True` when the signed shoelace area is positive (counter-clockwise winding).
- **Errors:** none.

### `Polygon(BaseGeometry)`
2D polygon with an exterior ring and zero or more interior rings (holes). The shell is auto-closed if needed.

- **Constructor:** `__init__(self, shell=None, holes=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `shell` | list / None | `None` | Exterior ring as `(x, y)` pairs; copied into a new list and auto-closed |
  | `holes` | list / None | `None` | Iterable of hole rings, each a list of `(x, y)` pairs |

- **Returns:** new `Polygon`. Sets `exterior` (LinearRing), `interiors` (list of LinearRing), and numeric attributes `area` (shell area minus hole areas), `length` (perimeter), `bounds`, `centroid` (`Point`; coordinate-average of exterior vertices, or `(0, 0)` when empty).
- **Errors:** none. Note: `area` is a stored float attribute, not a method — diverges from Shapely where `polygon.area` is a property.

#### `perimeter()`
- **Signature:** `perimeter()`
- **Parameters:** none
- **Returns:** `float` — same as `exterior.length`.
- **Errors:** none.

#### `contains(other)`
- **Signature:** `contains(other)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `other` | BaseGeometry | — | Candidate contained geometry |
- **Returns:** `bool` — ray-casting point-in-polygon test for a `Point` against the exterior ring; `False` for all other types (holes are not considered).
- **Errors:** none.

#### `within(other)`
- **Signature:** `within(other)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `other` | BaseGeometry | — | Candidate container |
- **Returns:** `bool` — `True` only if `other` is a `Polygon` that contains this polygon's centroid (approximation, not true polygon-within-polygon).
- **Errors:** none.

#### `intersects(other)`
- **Signature:** `intersects(other)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `other` | BaseGeometry | — | Other geometry |
- **Returns:** `bool` — axis-aligned bounding-box overlap test for a `Polygon`; `False` for other types.
- **Errors:** none.

#### `buffer(dist)`
- **Signature:** `buffer(dist)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `dist` | float | — | Dilation distance |
- **Returns:** `Polygon` — **STUB-ish**: not a true buffer; simply expands the bounding box by `dist` on all four sides (documented in the docstring as "approximate via bounding box expansion").
- **Errors:** none.

#### `wkt()`
- **Signature:** `wkt()`
- **Parameters:** none
- **Returns:** `str` — e.g. `'POLYGON ((0 0, 4 0, 4 4, 0 4, 0 0))'`, including hole rings.
- **Errors:** none.

### `MultiPoint(BaseGeometry)`
Collection of `Point`s.

- **Constructor:** `__init__(self, points=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `points` | list / None | `None` | Iterable of `Point` objects or `(x, y)` coordinate pairs; non-`Point` items are coerced via `Point(*p)` |

- **Returns:** new `MultiPoint` with `geoms` (list of `Point`) and flattened `_coords`.
- **Errors:** none.

#### `bounds()`
- **Signature:** `bounds()`
- **Parameters:** none
- **Returns:** `(min_x, min_y, max_x, max_y)` over all points, or `(0, 0, 0, 0)` when empty.
- **Errors:** none.
- Note: unlike `LineString`, `__init__` does not set a `bounds` attribute, so the method form works here.

#### `wkt()`
- **Signature:** `wkt()`
- **Parameters:** none
- **Returns:** `str` — e.g. `'MULTIPOINT (0 0, 1 1)'`.
- **Errors:** none.

### `MultiLineString(BaseGeometry)`
Collection of `LineString`s.

- **Constructor:** `__init__(self, lines=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `lines` | list / None | `None` | Iterable of `LineString` objects or coordinate lists; non-`LineString` items are coerced via `LineString(l)` |

- **Returns:** new `MultiLineString` with `geoms` and flattened `_coords`.
- **Errors:** none.

#### `length()`
- **Signature:** `length()`
- **Parameters:** none
- **Returns:** — intended sum of member lengths, but **broken as shipped**: it calls `g.length()` on each `LineString`, whose `length` is a stored float attribute, so this raises `TypeError: 'float' object is not callable` whenever the collection is non-empty.
- **Errors:** `TypeError` for any non-empty collection (attribute/method collision bug in the stub).

#### `bounds()`
- **Signature:** `bounds()`
- **Parameters:** none
- **Returns:** `(min_x, min_y, max_x, max_y)` over all member coordinates, or `(0, 0, 0, 0)` when empty.
- **Errors:** none.

#### `wkt()`
- **Signature:** `wkt()`
- **Parameters:** none
- **Returns:** `str` — e.g. `'MULTILINESTRING ((0 0, 1 1), (2 2, 3 3))'`.
- **Errors:** none.

### `MultiPolygon(BaseGeometry)`
Collection of `Polygon`s.

- **Constructor:** `__init__(self, polys=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `polys` | list / None | `None` | Iterable of `Polygon` objects or shell coordinate lists; non-`Polygon` items are coerced via `Polygon(p)` |

- **Returns:** new `MultiPolygon` with `geoms` (list of `Polygon`) and flattened `_coords`.
- **Errors:** none.

#### `area()`
- **Signature:** `area()`
- **Parameters:** none
- **Returns:** — intended sum of member areas, but **broken as shipped**: it calls `g.area()` on each `Polygon`, whose `area` is a stored float attribute, so this raises `TypeError: 'float' object is not callable` whenever the collection is non-empty.
- **Errors:** `TypeError` for any non-empty collection (same attribute/method collision as `MultiLineString.length()`).

#### `bounds()`
- **Signature:** `bounds()`
- **Parameters:** none
- **Returns:** `(min_x, min_y, max_x, max_y)` over all member coordinates, or `(0, 0, 0, 0)` when empty.
- **Errors:** none.

#### `wkt()`
- **Signature:** `wkt()`
- **Parameters:** none
- **Returns:** `str` — e.g. `'MULTIPOLYGON (((...)), ((...)))'`; member `POLYGON ` prefixes are stripped and re-wrapped.
- **Errors:** none.

### `GeometryCollection(BaseGeometry)`
Heterogeneous collection of any geometry objects.

- **Constructor:** `__init__(self, geoms=None)`

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `geoms` | list / None | `None` | Iterable of geometry objects; stored verbatim in `self.geoms` (no type coercion) |

- **Returns:** new `GeometryCollection` with `geoms` and flattened `_coords`.
- **Errors:** none.

#### `wkt()`
- **Signature:** `wkt()`
- **Parameters:** none
- **Returns:** `str` — e.g. `'GEOMETRYCOLLECTION (POINT (0 0), LINESTRING (0 0, 1 1))'`; concatenates members' `wkt()`.
- **Errors:** none.

## Example

```python
import shapely
from shapely.geometry import Point, LineString, Polygon, box

p = Point(1.0, 2.0)
line = LineString([(0, 0), (3, 4)])
print(line.length)              # 5.0 (attribute, not method)
print(p.distance(Point(4, 6)))  # 5.0

poly = box(0, 0, 4, 4)
print(poly.area)                # 16.0
print(poly.contains(Point(2, 2)))   # True
print(poly.wkt())               # POLYGON ((0 0, 4 0, 4 4, 0 4, 0 0))

# GeoJSON-style round trip
d = shapely.mapping(poly)
poly2 = shapely.shape(d)

# Minimal WKT parsing (outer ring only for POLYGON)
pt = shapely.wkt.loads('POINT (1.5 2.5)')
```
