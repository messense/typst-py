typst
=====

Python bindings to the `typst <https://github.com/typst/typst>`,
a new markup-based typesetting system that is powerful and easy to learn.

Installation
============

.. code-block:: bash

   pip install typst

Usage
=====

.. code-block:: python

    import datetime
    import typst


    # Compile `hello.typ` to PDF and save as `hello.pdf`
    typst.compile("hello.typ", output="hello.pdf")

    # Compile `hello.typ` to PNG and save as `hello.png`
    typst.compile("hello.typ", output="hello.png", format="png", ppi=144.0)

    # Or pass `hello.typ` content as bytes
    with open("hello.typ", "rb") as f:
        typst.compile(f.read(), output="hello.pdf")

    # Or return PDF content as bytes
    pdf_bytes = typst.compile("hello.typ")

    # Use a fixed creation timestamp for reproducible PDFs
    timestamp = datetime.datetime.fromtimestamp(0, datetime.timezone.utc)
    pdf_bytes = typst.compile("hello.typ", timestamp=timestamp)

    # Also for svg
    svg_bytes = typst.compile("hello.typ", format="svg")

    # Typst 0.15 minifies PDF, SVG, and HTML by default; pass pretty=True for
    # human-readable export output.
    svg_bytes = typst.compile("hello.typ", format="svg", pretty=True)

    # Multiple compatible PDF standards can be requested at once.
    pdf_bytes = typst.compile("hello.typ", pdf_standards=["a-2a", "ua-1"])

    # Skip PDF accessibility tags for smaller files, like the CLI's --no-pdf-tags.
    # Tags cannot be disabled for PDF/A-1a, PDF/A-2a, PDF/A-3a, and PDF/UA-1.
    pdf_bytes = typst.compile("hello.typ", pdf_tags=False)

    # For multi-page export (the template is the same as the typst cli)
    images = typst.compile("hello.typ", output="hello{n}.png", format="png")

    # Or use Compiler class to avoid reinitialization
    compiler = typst.Compiler()
    compiler.compile(input="hello.typ", format="png", ppi=144.0)

    # Optionally limit how many last compiles should be cached (defaults to 10)
    compiler = typst.Compiler(cache_max_age=2)
    compiler.compile(input="hello.typ", format="png", ppi=144.0)
    # or
    typst.compile("hello.typ", output="hello.pdf", cache_max_age=2)

    # Query something
    import json

    values = json.loads(typst.query("hello.typ", "<note>", field="value", one=True))

    # Or use Typst's newer eval-style query expression
    values = json.loads(typst.eval("hello.typ", "query(<note>).first().value"))

Packages
--------

Use ``package_path`` to point Typst at a local package directory and
``package_cache_path`` to control where downloaded ``@preview`` packages are cached:

.. code-block:: python

    import typst

    pdf = typst.compile(
        "main.typ",
        package_path="vendor",
        package_cache_path="vendor",
    )

Passing values
---------------

You can pass values to the compiled Typst file with the `sys_inputs` argument. For example:

.. code-block:: python

    import json
    import typst

    persons = [{"name": "John", "age": 35}, {"name": "Xoliswa", "age": 45}]
    sys_inputs = {"persons": json.dumps(persons)}

    typst.compile(input="main.typ", output="ages.pdf", sys_inputs=sys_inputs)

The following example shows how the passed data can be used in a Typst file.

.. code-block:: typst

    #let persons = json(bytes(sys.inputs.persons))

    #for person in persons [
    #person.name is #person.age years old. \
    ]

API reference
=============

.. automodule:: typst
   :members:
