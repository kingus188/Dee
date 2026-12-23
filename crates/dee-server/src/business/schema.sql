CREATE SCHEMA IF NOT EXISTS assistant;
SET search_path = assistant, public;
SET statement_timeout = '30s';

CREATE TABLE IF NOT EXISTS daylight_projects(
id TEXT PRIMARY KEY,name TEXT NOT NULL,description TEXT NOT NULL,color TEXT NOT NULL,deleted_at BIGINT,ordinal BIGSERIAL UNIQUE);
CREATE TABLE IF NOT EXISTS daylight_tasks(id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES daylight_projects(id),title TEXT NOT NULL,description TEXT NOT NULL,
status TEXT NOT NULL CHECK(status IN ('todo','doing','review','done')),priority TEXT NOT NULL CHECK(priority IN ('low','medium','high')),
color TEXT NOT NULL,due_date TEXT,tags TEXT NOT NULL CHECK(jsonb_typeof(tags::jsonb)='array'),checklist TEXT NOT NULL CHECK(jsonb_typeof(checklist::jsonb)='array'),created_at BIGINT NOT NULL,deleted_at BIGINT,position DOUBLE PRECISION NOT NULL);
CREATE INDEX IF NOT EXISTS daylight_tasks_project ON daylight_tasks(project_id);
CREATE TABLE IF NOT EXISTS daylight_imports(source TEXT PRIMARY KEY,imported_at BIGINT NOT NULL);
CREATE TABLE IF NOT EXISTS daylight_actions(key TEXT PRIMARY KEY,result TEXT NOT NULL CHECK(jsonb_typeof(result::jsonb)='object'));

CREATE TABLE IF NOT EXISTS daily_reports (
date TEXT PRIMARY KEY, markdown TEXT NOT NULL,
revision BIGINT NOT NULL, "updatedAt" TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS daily_report_imports (source TEXT PRIMARY KEY, imported_at BIGINT NOT NULL);

CREATE TABLE IF NOT EXISTS personal_notes (
id INTEGER PRIMARY KEY CHECK (id = 1), memos JSONB NOT NULL DEFAULT '[]', revision BIGINT NOT NULL DEFAULT 0);
INSERT INTO personal_notes(id) VALUES (1) ON CONFLICT DO NOTHING;
CREATE TABLE IF NOT EXISTS personal_note_imports (source TEXT PRIMARY KEY);
