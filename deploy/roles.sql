-- The one-time setup of the two roles of the indexer, run by a superuser:
--
--   psql --dbname postgres -v writer=bt_writer -v writer_password=... \
--        -v reader=bt_reader -v reader_password=... -v database=bt -f deploy/roles.sql
--
-- The writer owns the database and every table in it, and runs `migrate`, `ingest` and the
-- `checkpoint` commands. The reader may connect and read what the migrations grant, and runs
-- `serve` and `status`. Run it again at any time: it creates what is missing and gives the
-- writer every table that another role owns, such as the tables of a database that a superuser
-- migrated. docs/design/04-storage.md says why each statement is there.
\set ON_ERROR_STOP on

SELECT format('CREATE ROLE %I LOGIN PASSWORD %L', :'writer', :'writer_password')
WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = :'writer') \gexec
SELECT format('CREATE ROLE %I LOGIN PASSWORD %L', :'reader', :'reader_password')
WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = :'reader') \gexec
SELECT format('CREATE DATABASE %I OWNER %I', :'database', :'writer')
WHERE NOT EXISTS (SELECT FROM pg_database WHERE datname = :'database') \gexec

ALTER DATABASE :"database" OWNER TO :"writer";
REVOKE ALL ON DATABASE :"database" FROM PUBLIC;
GRANT CONNECT ON DATABASE :"database" TO :"reader";

\connect :"database"
SET client_min_messages = warning;
-- TimescaleDB is not a trusted extension, so only a superuser creates it.
CREATE EXTENSION IF NOT EXISTS timescaledb;

-- Migration 0021 grants SELECT to PUBLIC on the tables that the role that ran it creates later.
-- When a superuser ran it, the writer's own later tables need the same default.
ALTER DEFAULT PRIVILEGES FOR ROLE :"writer" IN SCHEMA public GRANT SELECT ON TABLES TO PUBLIC;

-- ALTER TABLE on a hypertable also gives the writer its chunks and its policy jobs.
SELECT format('ALTER TABLE public.%I OWNER TO %I', c.relname, :'writer')
FROM pg_class c
WHERE c.relnamespace = 'public'::regnamespace
  AND c.relkind IN ('r', 'p', 'v', 'm')
  AND c.relowner <> (SELECT oid FROM pg_roles WHERE rolname = :'writer')
  AND NOT EXISTS (SELECT FROM pg_depend d WHERE d.objid = c.oid AND d.deptype = 'e') \gexec
