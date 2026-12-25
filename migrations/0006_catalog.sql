-- The domain of the same app that this one sends visitors to. Without that
-- domain, it opens the app itself.
ALTER TABLE domains ADD COLUMN redirect_to TEXT REFERENCES domains (name) ON DELETE SET NULL;

-- What to run instead of what the image says, as a JSON list.
ALTER TABLE apps ADD COLUMN command TEXT;
-- Which app of the catalog it is, while its first steps are still shown.
ALTER TABLE apps ADD COLUMN catalog TEXT;
-- Whether it never ran, and has to go away if that does not work.
ALTER TABLE apps ADD COLUMN installing INTEGER NOT NULL DEFAULT 0;
