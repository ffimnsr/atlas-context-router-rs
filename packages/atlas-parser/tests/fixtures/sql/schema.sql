-- SQL external-profile fixture.
CREATE TABLE users (
    id INTEGER PRIMARY KEY,
    email TEXT UNIQUE,
    org_id INTEGER REFERENCES orgs(id)
);

CREATE VIEW active_users AS
SELECT * FROM users JOIN orgs ON orgs.id = users.org_id;
