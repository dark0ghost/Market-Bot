# Tasks

## 1. Анализ-фид (runtime → API)

- [x] 1.1 В `api/mod.rs` (или `api/feed.rs`): типы `AnalysisSnapshot` (ticker, updated_at,
  price, regime, technical, news, fundamental, decision — все секции `Option`), `AnalysisFeed`
  с `Arc<RwLock<BTreeMap<String, AnalysisSnapshot>>>` и методом `publish` на `try_lock`
- [x] 1.2 В `runtime/account_runner.rs`: после расчёта `decision` публиковать сниппет
  (цена/режим/теханализ/сентимент/фундаментал/решение) в фид; при ошибке/занятой блокировке —
  только debug-лог, тик не прерывать
- [x] 1.3 В `main.rs`: создать `AnalysisFeed` до сборки `AppState`, клонировать в state и в
  вызов(ы) `run_ai_account`

## 2. API: данные

- [x] 2.1 `AppState`: поле `decisions: Vec<Arc<RwLock<DecisionMemory>>>` и `analysis:
  Arc<AnalysisFeed>`; `main.rs` собирает Arc-ы памяти агентов до передачи агентов в луп
- [x] 2.2 `GET /api/positions`: флэттен позиций всех брокеров + `unavailable`; чистая функция
  агрегации + unit-тест (успех/сбой брокера/пустой вход)
- [x] 2.3 `GET /api/orders`: `get_orders(None)` по всем брокерам + `unavailable`; чистая
  функция + unit-тест
- [x] 2.4 `GET /api/decisions`: слияние `recent()` из всех памятей, сортировка по времени,
  `limit` (default 50, cap 200); чистая функция + unit-тест (слияние/сортировка/лимит/
  занятая блокировка)
- [x] 2.5 `GET /api/analysis`: отдача сниппетов фида, сортировка по тикеру
- [x] 2.6 JSON-fallback на неизвестный маршрут (404, `{"error":"not found"}`)

## 3. Дашборд-страница

- [x] 3.1 Таблицы Positions, Orders, Decisions, Analysis в HTML + polling в `refresh()`
  (по образцу существующих секций, без внешних ассетов)

## 4. Проверка

- [x] 4.1 `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test -p trader-bot`
  — зелёные
- [x] 4.2 Ручная проверка на mock-конфиге: `/api/positions`, `/api/orders`, `/api/decisions`,
  `/api/analysis`, неизвестный путь отдают ожидаемый JSON
- [x] 4.3 Обновить `plans/MIGRATION_STATUS.md` (пункт «Monitoring: dashboard показывает
  provider weights/signals»)
