BEGIN IMMEDIATE;
CREATE TABLE IF NOT EXISTS daylight_projects(
id TEXT UNIQUE NOT NULL,name TEXT NOT NULL,description TEXT NOT NULL,color TEXT NOT NULL,deleted_at BIGINT,ordinal INTEGER PRIMARY KEY);
CREATE TABLE IF NOT EXISTS daylight_tasks(id TEXT PRIMARY KEY,project_id TEXT NOT NULL REFERENCES daylight_projects(id),title TEXT NOT NULL,description TEXT NOT NULL,
status TEXT NOT NULL CHECK(status IN ('todo','doing','review','done')),priority TEXT NOT NULL CHECK(priority IN ('low','medium','high')),
color TEXT NOT NULL,due_date TEXT,tags TEXT NOT NULL CHECK(json_type(tags)='array'),checklist TEXT NOT NULL CHECK(json_type(checklist)='array'),created_at BIGINT NOT NULL,deleted_at BIGINT,position REAL NOT NULL,version INTEGER NOT NULL DEFAULT 1);
CREATE INDEX IF NOT EXISTS daylight_tasks_project ON daylight_tasks(project_id);
CREATE TABLE IF NOT EXISTS daylight_actions(key TEXT PRIMARY KEY,result TEXT NOT NULL CHECK(json_type(result)='object'));

CREATE TABLE IF NOT EXISTS daily_reports (
date TEXT PRIMARY KEY, markdown TEXT NOT NULL,
revision BIGINT NOT NULL, "updatedAt" TEXT NOT NULL);

CREATE TABLE IF NOT EXISTS personal_notes (
id INTEGER PRIMARY KEY CHECK (id = 1), memos TEXT NOT NULL DEFAULT '[]', revision BIGINT NOT NULL DEFAULT 0);
INSERT INTO personal_notes(id) VALUES (1) ON CONFLICT DO NOTHING;
CREATE TRIGGER IF NOT EXISTS daylight_task_version AFTER UPDATE ON daylight_tasks
WHEN NEW.version = OLD.version BEGIN
    UPDATE daylight_tasks SET version = OLD.version + 1 WHERE id = NEW.id;
END;
COMMIT;
