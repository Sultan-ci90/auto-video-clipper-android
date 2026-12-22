-- Store precomputed YuNet slice framing analysis for 1:1 Studio 9:16 preview and render parity
ALTER TABLE candidates ADD COLUMN framing_plan_json TEXT;
