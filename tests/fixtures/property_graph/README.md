# property_graph contract fixtures

`example.json` is the `property_graph` output for `team.csv` with `team.schema.yaml`,
written by:

```bash
ontology-anything extract tests/fixtures/property_graph/team.csv \
  --schema tests/fixtures/property_graph/team.schema.yaml \
  --offline -m strict -f property_graph -o example.json
```

`meta.contract` is `ontology-anything-property-graph` and `meta.contract_version` is
`1.2`. 1.1 adds `schema.entity_types[].auto_ontology_mcp` (`table` and `columns`, property
name to column name), the names the same input gets in the `auto_ontology_mcp` output.
1.2 adds both ends to every `held[]` relation: `source_name`, `target_name`,
`source_type`, `target_type`, and `source_id` / `target_id` when that end is in
`entities` (an end that was itself held has a name and type but no id). `name`
(`"A -> B"`) and the other keys stay as they were.
Meta Ontology Lean keeps a copy of `example.json` as its contract.
`tests/property_graph_contract.rs` fails when the output's shape (every key path and
value type) or schema drifts from it. A new key raises the minor version; renaming or
removing a key raises the major one. Regenerate the file with the command above when the
shape changes on purpose.

`held-example.json` pins the shape of `held`. It is written by:

```bash
ontology-anything extract tests/fixtures/property_graph/held.txt \
  --schema tests/fixtures/property_graph/held.schema.yaml \
  --strategy tests/fixtures/property_graph/held_plugin.py \
  -m strict --check-direction --pretty -o held-example.json
```

- `team.csv`: `examples/team.csv` with the header `employee,title,product,language,team`.
- `team.schema.yaml`: a schema where `Employee` and `Team` carry an `iri` the user wrote
  and `Product` and `MEMBER_OF` get one from the built-in schema.org table, so the
  example shows both values of `iri_source`. The pair is group B of the trilogy loop; the
auto-ontology-mcp store export it round-trips through is `../aom/store_export_group_b.json`.
- `names-a.csv`, `names-a.schema.yaml`: types and properties named in Korean (`직원`,
  `직함`), whose table and column names auto-ontology-mcp hashes (`entity_9fb47775s`,
  `col_f4d600b7`), so a reader must take them from `auto_ontology_mcp` in the schema.
- `owl-schema.ttl`: an OWL schema with rules the reader cannot hold (`owl:disjointWith`,
  `owl:equivalentClass`, `owl:inverseOf`, a class defined by an `owl:Restriction`); each
  is reported in `meta.warnings`.
- `held.txt`, `held.schema.yaml`, `held_plugin.py`: a schema with `TAKES` ends swapped
  (`Medication -> Patient`) and an offline strategy that, like a model shown the schema,
  writes `ticagrelor TAKES Elliot Marsh` when the ends are shown and `Elliot Marsh TAKES
  ticagrelor` when they are hidden. It also types the prescriber as a `Patient`, so
  `PRESCRIBED` is held as an ordinary `schema_violation`. `tests/direction_check.rs`
  runs it with and without `--check-direction`.

`owl-rules.ttl` is an OWL schema in Turtle that states every rule `--schema` keeps
(`rdfs:subClassOf`, `owl:AllDisjointClasses`, cardinality restrictions,
`owl:FunctionalProperty` / `owl:InverseFunctionalProperty`, `owl:oneOf`, `owl:hasKey`,
a QUDT unit, `owl:IrreflexiveProperty`, `owl:differentFrom` / `owl:AllDifferent`
when the individuals share a class, the class IRIs, `owl:equivalentClass` and
`owl:equivalentProperty`), plus `owl:inverseOf` and a SHACL shape, which it cannot hold
and reports. Rule keys under `schema` (`disjoint_with`, a property's `unit`) appear only
when the input schema states them, so they leave `example.json` and the version as they
are. `tests/schema_rules.rs` also runs `held.txt` in `--mode open` beside `strict`: open
mode withholds the schema, so `TAKES` comes out in the document's direction.
