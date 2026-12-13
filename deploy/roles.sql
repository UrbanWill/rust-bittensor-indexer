-- The one-time setup of the two roles of the indexer, run by a superuser:
--
--   read -rs DB_WRITER_PASSWORD && read -rs DB_READER_PASSWORD
--   export DB_WRITER_PASSWORD DB_READER_PASSWORD
--   psql --dbname postgres -v writer=bt_writer -v reader=bt_reader -v database=bt \
--        -f deploy/roles.sql
--
-- The passwords come from the environment, so that no process list or shell history shows
-- them. A role that exists keeps its password, and needs none.
--
-- The writer owns the database and every table in it, and runs `migrate`, `ingest` and the
-- `checkpoint` commands. The reader may connect and read what the migrations grant, and runs
-- `serve` and `status`. Run it again at any time: it creates what is missing and gives the
-- writer every table that another role owns, such as the tables of a database that a superuser
-- migrated. docs/design/04-storage.md says why each statement is there.
\set ON_ERROR_STOP on

\getenv writer_password DB_WRITER_PASSWORD
\getenv reader_password DB_READER_PASSWORD
\if :{?writer_password}
\else
\set writer_password ''
\endif
\if :{?reader_password}
\else
\set reader_password ''
\endif

SELECT CASE WHEN p.password = ''
    THEN format('DO $$BEGIN RAISE EXCEPTION %L; END$$',
        format('the role %s does not exist. Set %s to create it', p.role, p.variable))
    ELSE format('CREATE ROLE %I LOGIN PASSWORD %L', p.role, p.password) END
FROM (VALUES (1, :'writer', :'writer_password', 'DB_WRITER_PASSWORD'),
             (2, :'reader', :'reader_password', 'DB_READER_PASSWORD')) p (n, role, password, variable)
WHERE NOT EXISTS (SELECT FROM pg_roles WHERE rolname = p.role)
ORDER BY p.n \gexec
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
