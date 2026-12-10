-- Wipe: drop every table matcha creates (reverse order so FKs don't block).
-- Intended for `matcha reset` and re-init. Nothing here is idempotent by
-- definition — tables may or may not exist.

DROP TABLE IF EXISTS evaluations;
DROP TABLE IF EXISTS agent_versions;
DROP TABLE IF EXISTS agents;
DROP TABLE IF EXISTS row_vecs;
DROP TABLE IF EXISTS chunks;
DROP TABLE IF EXISTS indexed_files;
DROP TABLE IF EXISTS findings;
DROP TABLE IF EXISTS tasks;
DROP TABLE IF EXISTS entries;
DROP TABLE IF EXISTS memories;
DROP TABLE IF EXISTS project_refs;
DROP TABLE IF EXISTS projects;
DROP TABLE IF EXISTS skill_versions;
DROP TABLE IF EXISTS skills;
DROP TABLE IF EXISTS meta;
