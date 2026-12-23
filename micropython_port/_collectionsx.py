"""Names `collections` does not have in the C module; `collections.<name>`
finds them here (nexusai_mp.c, stdlibx_attr).

No __repr__: json.dumps() prints a dict subclass through it, so both classes
print as a plain dict."""


class defaultdict(dict):
    def __init__(self, default_factory=None, *args, **kwargs):
        if default_factory is not None and not callable(default_factory):
            raise TypeError("the first argument must be callable or None")
        # dict() of this VM does not take a dict SUBCLASS; its items() it does.
        super().__init__(*[a.items() if isinstance(a, dict) else a for a in args], **kwargs)
        self.default_factory = default_factory

    def __getitem__(self, key):
        if key not in self:
            if self.default_factory is None:
                raise KeyError(key)
            self[key] = self.default_factory()
        return super().__getitem__(key)

    def copy(self):
        return defaultdict(self.default_factory, self.items())


class Counter(dict):
    def __init__(self, iterable=None, **kwargs):
        super().__init__()
        self.update(iterable, **kwargs)

    def __getitem__(self, key):
        return super().__getitem__(key) if key in self else 0

    def _add(self, iterable, kwargs, sign):
        for source in (iterable, kwargs):
            if source is None:
                continue
            if isinstance(source, dict):
                for key, n in source.items():
                    self[key] = self[key] + sign * n
            else:
                for key in source:
                    self[key] = self[key] + sign

    def update(self, iterable=None, **kwargs):
        self._add(iterable, kwargs, 1)

    def subtract(self, iterable=None, **kwargs):
        self._add(iterable, kwargs, -1)

    def copy(self):
        return Counter(self)

    def total(self):
        return sum(self.values())

    def elements(self):
        for key, n in self.items():
            for _ in range(n):
                yield key

    def most_common(self, n=None):
        items = sorted(self.items(), key=lambda kv: kv[1], reverse=True)
        return items if n is None else items[:n]

    def _merge(self, other, sign):
        out = Counter()
        for key in set(self) | set(other):
            n = self[key] + sign * other[key]
            if n > 0:
                out[key] = n
        return out

    def __add__(self, other):
        return self._merge(other, 1)

    def __sub__(self, other):
        return self._merge(other, -1)
