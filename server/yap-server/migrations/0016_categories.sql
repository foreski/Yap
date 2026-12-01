-- Categories were only a label string on channels, so a category with no channels vanished from
-- the sidebar. A row here keeps the label (and its order) while it is still empty.
CREATE TABLE categories (
    space_id INTEGER NOT NULL,
    name TEXT NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (space_id, name)
);
