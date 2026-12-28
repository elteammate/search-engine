// Exact index keys; document IDs are always returned.
let title = load(TITLE, "rust", NONE);
let content = load(CONTENT, "rust", NONE);
let search = load(CONTENT, "search", NONE);

((title | content) & search).limit(3)
