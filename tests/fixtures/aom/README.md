# auto-ontology-mcp contract fixtures

Copied from [auto-ontology-mcp](https://github.com/gogoymh/auto-ontology-mcp) at main
(commit `3db7a228f61dc38184f47e58b2e24c4c324595a1`, AOM-225: facts keep their history as
`superseded` / `retracted`). `tests/aom_contract.rs` checks the `auto_ontology_mcp` output
against them.

- `tool_schemas.json`: the JSON Schema of the arguments of `define_entity`, `add_records`,
  `save_concept`, `save_passages`, `save_glossary` and `ingest_ontology_anything`, as the
  FastMCP server lists them (`build_server().list_tools()`, each tool's `parameters`).
- `export_ontology.json`: an `export_ontology(format="json")` document from a knowledge
  store holding `Organization`, `Project` (with `owner: ref:Organization`) and `Person`
  (with `employer: ref:Organization` and `leads: ref:Project`) plus one concept. The
  datasource URL is replaced with a placeholder.

- `store_export_group_b.json`: what `export_ontology(format="json")` returned after the
  `auto_ontology_mcp` output for `../property_graph/team.csv` with
  `../property_graph/team.schema.yaml` (group B) was loaded into an empty store
  (`define_entity`, `add_records`, then `save_concept`, each with the output's `source`).
  Made with auto-ontology-mcp at commit `51157656b46afa2519ca0110070addad6dfd48b1`.
- `store_export_with_mappings.json`: the same store with group A
  (`Person`, `Project`, `Organization`) loaded too, then the mappings Meta Ontology Lean
  writes back: `save_concept` `Person` with `same_as Employee` and `is_a Staff`, and
  `set_relationship` `persons.name` = `employees.name`.

Both have the datasource URL replaced with a placeholder.

- `export_with_rules.json`: hand-written, not exported. An `export_ontology` document whose
  Terms, columns, root `constraints`, `relationships` and `term_relations` state every rule
  `--schema` keeps (`subclass_of`, `disjoint_with`, `cardinality`, `enum`, `key`, `unit`,
  `constraints`, `iri`, `same_as`) plus four it cannot read. `tests/schema_rules.rs` checks
  both against the `property_graph` output and its warnings.

To refresh, clone auto-ontology-mcp into a scratch folder outside this repository, check
out the commit, save the script below as `dump.py` in another scratch folder, run
`AUTO_ONTOLOGY_HOME=<scratch home> uv run python <path>/dump.py > tool_schemas.json` in the
checkout, and copy the result here with the new commit hash:

```python
import asyncio, json
from auto_ontology_mcp.server import build_server
tools = asyncio.run(build_server().list_tools())
names = {
    "define_entity",
    "add_records",
    "save_concept",
    "save_passages",
    "save_glossary",
    "ingest_ontology_anything",
}
print(json.dumps({t.name: t.parameters for t in tools if t.name in names}, indent=2, sort_keys=True))
```

Bump `CONTRACT_VERSION` in `src/serializer/auto_ontology_mcp.rs` when the output shape changes.
