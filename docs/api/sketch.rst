Sketch
======

.. currentmodule:: pyskani

.. autoclass:: pyskani.Sketch
   :special-members: __init__
   :inherited-members:
   :members:

Example
-------

Sketch a genome once, cache it, and use it to query a database:

.. code-block:: python

    import pathlib
    import pyskani

    cache = pathlib.Path(f"k12-{pyskani.__version__}.bin")
    if cache.exists():
        sketch = pyskani.Sketch.from_bytes(cache.read_bytes())
    else:
        sketch = pyskani.Sketch.from_sequences("E. coli K12", *contigs)
        cache.write_bytes(sketch.to_bytes())

    hits = database.query_sketch(sketch)

The sketch must have the same ``compression``, ``marker_compression`` and
``k`` parameters as the database, otherwise a `ValueError` is raised.

.. warning::

    The binary format of `Sketch.to_bytes` is only meant for a local, trusted
    cache: never load data from an untrusted source with `Sketch.from_bytes`.
    The format is specific to the version of ``pyskani`` that wrote it, so
    include `pyskani.__version__` in the cache key, and recompute the sketches
    after an update. Use `Database.save` for long-term storage or to exchange
    data with ``skani``.
