# Tasks

Код реализован и закоммичен на ветке `new_integration` (план 09, этапы C/D/E); задачи
отмечены как выполненные со ссылками на коммиты.

## 1. Хранилище состояния (этап C)

- [x] 1.1 Крейт `mb-store`: трейт `Store`, `MemoryStore`, схема `New*Row`/`*Row`;
  миграции встроенным SQL под `pg_advisory_xact_lock(1869770900)` — `b94fffd`
- [x] 1.2 `PostgresStore` + `PostgresSyncClient` (мост в выделенный поток); конфиг
  `[db].enabled` + `DATABASE_URL`; без БД — `MemoryStore` — `0c62525`
- [x] 1.3 Журналирование ордеров/сделок и equity-снапшотов в рантайме аккаунта — `0552acd`
- [x] 1.4 Снапшоты решений с происхождением сигналов (`SignalSnapshot` в `SignalStore`) — `62baa88`
- [x] 1.5 Live-тест Postgres (`#[ignore]`, `DATABASE_URL`): все SQL-пути, порядок тикеров — коммит `b94fffd`

## 2. Слои, время, телеметрия (этап D)

- [x] 2.1 `mb-config` — лист (перенос конфигов, реэкспорт старых модулей) — `feecabc`
- [x] 2.2 Грид-движок → `mb-execution::grid`; `GridLevel`/`GridState`/`Clock`/`TradingCalendar` → `mb-core`;
  `mb-strategy` — только сигналы; тест графа слоёв — `15b8669`
- [x] 2.3 `Clock` (`SystemClock`/`FixedClock`) в рантайме; тесты дневных границ анкеров — `bead9a3`
- [x] 2.4 Супервизия дашборда и health-сервера — `d79972b`
- [x] 2.5 `BotMetrics` на `/metrics` health-сервера — `23d085d`
- [x] 2.6 E2E-тест покупки через `run_ai_account` и `MockBroker` — `fbb856a`
- [x] 2.7 Трейсинг событий решений в JSONL (`TRACING_FILE`/`TRACING_FILTER`) — `4fb5c66`
- [x] 2.8 RSS/MOEX fetchers за трейтами — `efa87c5`

## 3. LLM-шлюз (этап E)

- [x] 3.1 Контракт `ChatProvider` (`ChatRequest`/`ChatResponse`/`LlmError`), think-strip — `4199868`
- [x] 3.2 `OpenAiCompatibleProvider`: Bearer из env, 429 Retry-After, 5xx backoff+jitter,
  capability-гейт `response_format`; HTTP-стаб тесты — `4199868`
- [x] 3.3 Перевод всех вызовчиков на `Arc<dyn ChatProvider>`, удаление легаси-портов — `94e4d3f`
- [x] 3.4 Конфиг `[llm]`: провайдеры, роли, `allow_cloud`, валидация; `ChainedProvider`
  с breaker'ом; выключатель `LLM_DISABLED`/`enabled=false` с WARN по аккаунтам — `6dae9e2`
- [x] 3.5 `MeteredChatProvider` + `--llm` оценка провайдера на регрессии (токены, p50/p95,
  стоимость через `LLM_COST_PER_1M_TOKENS`); сервис `llamacpp` в compose; `collect.py`
  на OpenAI-интерфейс — `70667ce`
- [x] 3.6 Токен-гейт research на `usage` провайдера — `70667ce`

## 4. Документация и проверка

- [x] 4.1 CHANGELOG, README, AGENTS.md по этапам D и E — `a351731`, `767a7f2`
- [x] 4.2 Финальная проверка: fmt + clippy `-D warnings`, 583 passed / 0 failed / 12 ignored,
  `docker compose config` валиден, дерево чистое
