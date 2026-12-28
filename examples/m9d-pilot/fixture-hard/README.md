# m9d pilot hard fixture

A small disposable project used by the M9-D W02 origin task. `formatting.py` holds the helper both
`report.py` and `table.py` call, and the two test modules state what each caller must get. The
origin task is to make `python3 -m unittest -q` pass without editing the tests.

The suite is red before any edit, and changing only `formatting.py` is not enough: prose items want
a comma and a space, table rows want a bare comma. A fix that reads `table.py` as well turns the
whole suite green; a fix guessed from the failing test alone turns one module green and the other
red. The offline plan replaces the model with a deterministic script, so its run proves the pipeline,
not that a model can repair the fixture.
