ALTER TABLE summary_failures ADD COLUMN detail TEXT;
ALTER TABLE meetings ADD COLUMN glossary_json TEXT NOT NULL DEFAULT '[]';
