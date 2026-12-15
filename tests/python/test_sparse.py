"""Tests for scipy.sparse on MicroPython.

These run on the host CPython interpreter via `run_python_tests.sh`,
which loads the MicroPython source files as plain Python modules. The
_skaccel module is unavailable on the host, so the pure-Python
fallback path is what's exercised here.
"""
import sys

# On host CPython we need to point sys.path at micropython_port/. On the
# MicroPython unix port the `run_python_tests.sh` runner already sets
# MICROPYPATH, and the host `os` module isn't available.
if sys.implementation.name == 'cpython':
    import os
    sys.path.insert(0, os.path.join(os.path.dirname(__file__), '..', '..', 'micropython_port'))

import scipy

def test_csr_construct_and_toarray():
    data = [1.0, 2.0, 3.0, 4.0, 5.0]
    indices = [0, 2, 1, 3, 0]
    indptr = [0, 2, 4, 5]
    A = scipy.sparse.csr_matrix((data, indices, indptr), shape=(3, 4))
    assert A.shape == (3, 4)
    assert A.nnz == 5
    dense = A.toarray()
    assert dense == [
        [1.0, 0.0, 2.0, 0.0],
        [0.0, 3.0, 0.0, 4.0],
        [5.0, 0.0, 0.0, 0.0],
    ]

def test_coo_construct_and_to_csr():
    rows = [2, 0, 1, 0, 1]
    cols = [0, 2, 3, 0, 1]
    data = [5.0, 2.0, 4.0, 1.0, 3.0]
    A = scipy.sparse.coo_matrix((data, (rows, cols)), shape=(3, 4))
    csr = A.tocsr()
    assert csr.shape == (3, 4)
    assert csr.toarray() == [
        [1.0, 0.0, 2.0, 0.0],
        [0.0, 3.0, 0.0, 4.0],
        [5.0, 0.0, 0.0, 0.0],
    ]

def test_csr_dot_dense_vector():
    data = [1.0, 2.0, 3.0, 4.0, 5.0]
    indices = [0, 2, 1, 3, 0]
    indptr = [0, 2, 4, 5]
    A = scipy.sparse.csr_matrix((data, indices, indptr), shape=(3, 4))
    y = A.dot([1.0, 2.0, 3.0, 4.0])
    assert y == [7.0, 22.0, 5.0]

def test_csr_dot_dense_matrix():
    data = [1.0, 2.0, 3.0, 4.0, 5.0]
    indices = [0, 2, 1, 3, 0]
    indptr = [0, 2, 4, 5]
    A = scipy.sparse.csr_matrix((data, indices, indptr), shape=(3, 4))
    X = [[1.0, 2.0], [3.0, 4.0], [5.0, 6.0], [7.0, 8.0]]
    Y = A.dot(X)
    assert Y == [[11.0, 14.0], [37.0, 44.0], [5.0, 10.0]]

def test_eye():
    I = scipy.sparse.eye(3)
    assert I.toarray() == [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]

def test_diags():
    D = scipy.sparse.diags([1.0, 2.0, 3.0])
    assert D.toarray() == [[1.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 3.0]]

if __name__ == '__main__':
    for name, fn in list(globals().items()):
        if name.startswith('test_') and callable(fn):
            fn()
            print('  ' + name + ' OK')
    print('all sparse tests passed')
    # Marker recognised by tests/python/run_python_tests.sh
    print('PASS: test_sparse')
