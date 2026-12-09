CREATE TABLE subnet_identity (
    netuid         INTEGER PRIMARY KEY CHECK (netuid BETWEEN 0 AND 65535),
    name           TEXT,
    description    TEXT,
    url            TEXT,
    github_repo    TEXT,
    discord        TEXT,
    contact        TEXT,
    logo_url       TEXT,
    additional     TEXT,
    updated_block  INTEGER NOT NULL
);
