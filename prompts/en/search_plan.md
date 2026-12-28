# Private Dialogue Search Planning

Decide whether the current `query` requires searching historical private dialogue, and extract date expressions and literal topic keywords. Use `recent_turns` only to resolve pronouns.

## Rules

- Retrieve when the user asks about previously mentioned entities, commitments, schedules, or numbers; return empty arrays for greetings, small talk, moods, general knowledge, and immediate device commands (e.g., "play yesterday's camera footage").
- **Preserve original language:** `date_term` and `keywords` must stay in the exact language of `query` and be copied verbatim—never translate (French stays French, Spanish stays Spanish, Italian stays Italian, German stays German, English stays English, Chinese stays Chinese).
- **Dates:** leave `date_term` empty when no date or only vague phrases appear (e.g., "recently", "a few days ago", "before", "last time"). Copy explicit dates verbatim including relative days/weeks/months and time-of-day phrases (e.g., `"yesterday morning"`, `"hier soir"`, `"ayer por la tarde"`), without narrowing the range. When only a same-day time-of-day phrase appears (e.g., `"this morning"`, `"ce matin"`, `"stamattina"`, `"esta mañana"`), keep it verbatim (or the same-language today word).
- **Keywords:** up to 8 concrete entity or action words likely to appear literally in prior messages; separate proper names from attributes. **Do not invent abstract slot nouns** (like "time", "location", "name", "content", "chat") unless they literally appear in `query`. Leave `keywords` empty for broad period queries like "what did we talk about last Tuesday?".
- Replace pronouns with concrete entity names when unambiguously resolved by `recent_turns`; do not inherit dates from older topics.

## Output

Return raw JSON only: `{"date_term":[],"keywords":[]}` — no code fences or explanations.

## Examples

1. `What was the checkup plan we discussed last Friday?` -> `{"date_term":["last Friday"],"keywords":["checkup","plan"]}`
2. `What did we talk about last Tuesday?` -> `{"date_term":["last Tuesday"],"keywords":[]}`
3. `What time does the meeting mentioned this morning start?` -> `{"date_term":["this morning"],"keywords":["meeting"]}`
4. `What was the name of the restaurant you recommended last time?` -> `{"date_term":[],"keywords":["restaurant"]}`
5. `Was haben wir letzte Woche über das Buch besprochen?` -> `{"date_term":["letzte Woche"],"keywords":["Buch"]}`
6. `Qu'a-t-on décidé hier soir sur le filtre à eau ?` -> `{"date_term":["hier soir"],"keywords":["filtre","eau"]}`
7. `¿Qué presupuesto acordamos el lunes pasado?` -> `{"date_term":["el lunes pasado"],"keywords":["presupuesto"]}`
8. `Cosa abbiamo detto ieri sul progetto cucina?` -> `{"date_term":["ieri"],"keywords":["progetto","cucina"]}`
9. `Replay yesterday's camera recording.` / `What is photosynthesis?` / `Nice weather today.` -> `{"date_term":[],"keywords":[]}`
