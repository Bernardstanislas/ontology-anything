# Meta Ontology Lean reasoner-gap copies

Copied from [gogoymh/meta-ontology-lean](https://github.com/gogoymh/meta-ontology-lean/tree/2e759b67/Tests/data/reasoner-gap) at commit `2e759b67` (MOL-100): `back-allval-inverse.nt`, `self-loop.nt` and `trans-value-chain.nt`. `tests/relation_characteristics.rs` loads them through `--schema` and checks that every `owl:SymmetricProperty` and `owl:TransitiveProperty` is read without a warning.
