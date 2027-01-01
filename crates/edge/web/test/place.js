// What the node writes into its page, for the modules that read it. Has to be imported before them.
// The settings are those of config/weather-forecast-project.yaml, crates/edge/tests/page.rs compares them.

const PLACE = '{"area":{"id":"area7","name":"Ала-Арча"},"timezone":"Asia/Bishkek","grid":{"cols":235,"rows":235,"cell_m":30},"station":{"id":"hut","name":"Хижина Рацека","lat":42.53494,"lon":74.528937,"elevation_m":3370.0,"row":51,"col":59}}';

globalThis.document = { getElementById: (id) => (id === 'place-data' ? { textContent: PLACE } : null) };
