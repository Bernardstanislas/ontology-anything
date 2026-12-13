-- The reference ontology as PostgreSQL DDL. Tables that INHERIT the same parent are
-- subclasses of it and disjoint with each other.
CREATE TABLE party (
    name TEXT PRIMARY KEY
);

CREATE TABLE city (
    name TEXT PRIMARY KEY
);

CREATE TABLE company (
    status TEXT CHECK (status IN ('active', 'closed')),
    located_in TEXT REFERENCES city (name)
) INHERITS (party);

CREATE TABLE person (
    email VARCHAR(254) PRIMARY KEY,
    works_for TEXT,
    FOREIGN KEY (works_for) REFERENCES company (name)
) INHERITS (party);
