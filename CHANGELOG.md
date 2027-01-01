# Changelog

Все изменения в проекте Market Bot.

## [Unreleased] - 2026-12-11

### Изменено

#### Рестарт-безопасность (план 09, этап A)
- Трейт `Broker` обрёл `get_stop_orders(instrument)` и `cancel_stop_order(id)`:
  у T-Invest стопы — отдельный сервис, и обычный `cancel_order` их не доставал,
  поэтому после закрытия позиции по решению трекера родственный стоп оставался
  жить и мог развернуть экспозицию. T-Invest реализует оба метода; Mock
  перечисляет свои отложенные стопы; Finam работает через обычную отмену
  (умолчание трейта).
- Открытые позиции трекера с их стоп-id, якорь дневного убытка и книга каждой
  сетки переживают рестарт: зеркалятся в `state_dir` (`data/state` по
  умолчанию; `positions.json`, `day_start.json`, `grid-<figi>.json` на аккаунт),
  запись атомарная (temp → rename).
- Сетка на рестарте продолжается из своей книги, а не дублируется: живые
  ордера остаются на уровнях, исполненные за время простоя получают встречный
  ордер при первом ребалансе. Ордера на инструменте, которых нет в книге,
  обрабатывает `grid_config.restart`: `"cancel"` (умолчание) или `"keep"`.
- `run_grid_account` передаёт рисковые лимиты аккаунта в сетку: раньше гейт
  плана 01 до сетки не дотащили, и она торговала без дневного стопа убытка,
  лимита позиций и резерва баланса.
- Тик сверяет стопы с брокером после первого успешного `sync` и отменяет
  осиротевшие стопы позиций, закрытых на стороне брокера.
- Тесты: сценарий рестарта на тиках (`run_ai_account` + `MockBroker`),
  направленность стопов Mock-а (TP срабатывает на росте — раньше любой
  Sell-стоп триггерился на падении), книга сетки, якорь дня; 522 теста.

#### Таймауты и разделение циклов (план 09, этап B)
- Каждый внешний вызов ограничен таймаутом. Брокер: декоратор `TimedBroker`
  в `mb-runtime` оборачивает `Arc<dyn Broker>` (одна обёртка для всех брокеров,
  `broker_timeout_secs`, по умолчанию 10 с); таймаут — ошибка, вызывающие
  закрываются (fail closed), а сверка на следующем тике замечает, что брокер
  исполнил. LLM: `OllamaProvider::with_timeout` (`llm_config.timeout_secs`,
  по умолчанию 120 с) — зависший Ollama возвращает ошибку, а не держит тик;
  таймауты также у HTTP-клиента Finam и сетевого логгера.
- RSS-фиды запрашиваются конкурентно (`join_all`); неудачный фид кешируется
  негативно на 60 с (успешный — на 300 с), поэтому упавший фид не дёргается
  каждым инструментом на каждом тике.
- `use_finbert` и `use_perplexica` — per-account: сервис создаётся, если его
  запросил хоть один `ai`-аккаунт, а каждый аккаунт пользуется им только по
  своему флагу (раньше флаги брались у первого аккаунта на все).
- Тик `run_ai_account` разделён на быстрый и медленный. Быстрый (сверка,
  филлы, выходы, риск-гейт, ордера) последователен и не ждёт RSS, Perplexica
  или LLM. Медленный проход (`run_slow_pass`, `mb-runtime/src/slow_pass.rs`)
  идёт своей задачей по расписанию `slow_pass_interval_secs`, конкурентно по
  инструментам с семафором `slow_pass_concurrency`, и пишет
  `SignalSnapshot { ticker, computed_at, news, fundamentals, research }` в
  `SignalStore`.
- `SignalStore` (трейт рядом с `ResearchStore` в `mb-research`): реализации
  `MemorySignalStore` (по умолчанию) и `RedisSignalStore` (TTL =
  `signal_max_age_secs`, подключается, когда включён research graph на Redis).
  Снапшот старше `signal_max_age_secs` тик игнорирует (решение без входа,
  WARN с возрастом); `computed_at` попадает в `DecisionRecord` и выгрузку
  датасета.
- `/api/ready` рядом с liveness: брокеры отвечают в пределах 2 с, ни один
  снапшот не старше `signal_max_age_secs`; иначе 503 с причиной.
- Тесты: `TimedBroker` (зависший `balance` ограничен), таймаут Ollama на
  зависшем сервере, негативный кеш RSS, снапшоты (memory/Redis roundtrip),
  медленный проход только для `ai`, тик читает снапшот / без снапшота /
  устаревший снапшот игнорируется, зависший LLM не держит тик, `/api/ready`;
  538 тестов (10 ignored — живые интеграции).

#### Postgres: состояние и данные «как было в момент T» (план 09, этап C)
- Новый workspace-крейт `mb-store` (чистый Rust-драйвер `tokio-postgres`, без
  C-зависимостей): `Store` trait, `PostgresStore` с миграциями при старте,
  `MemoryStore` для тестов и `PostgresSyncClient` для синхронного
  `runtime_state`. Таблицы: `runtime_state`, `news_items`, `sentiment_scores`,
  `decisions`, `orders`, `fills`, `equity_snapshots`, `calibration_outcomes`,
  `signal_snapshots`, `price_samples`, `outcome_labels`.
- Конфиг `[db]`: `enabled` (по умолчанию `false`), `url_env` (по умолчанию
  `DATABASE_URL`). Без БД или при ошибке подключения бот продолжает работать
  как раньше (предупреждение в лог). С включённой БД `positions.json`,
  `day_start.json` и книги сеток переезжают в `runtime_state(account_id, key)`
  с однократной миграцией существующих JSON-файлов.
- Медленный проход пишет сырые новости (дедуп по GUID/хешу заголовка, тикеры
  в `tickers[]`), сентимент с моделью и версией (`finbert-onnx`/`ollama`) и
  снапшот сигналов; тик журналирует решения с `DecisionSnapshot` (контекст
  на момент решения), ордера, филлы, эквити и ценовые сэмплы.
- `PredictionTracker`/`SupervisorAgent` загружают `calibration_outcomes` при
  старте и записывают новые исходы (подписи: тикер, предсказание, уверенность,
  результат, PnL).
- Метки исходов: фоновый лейблер раз в минуту строит форвард-доходности
  «новость × тикер» на горизонтах `1h`/`1d` по `price_samples`;
  `trader-bot --export-labels labels.jsonl` отдаёт оба вида меток, а
  `training/data_collection/agreement.py` печатает согласованность сентимента
  (LLM/FinBERT) с исходом по горизонтам.
- Replay решений на записанных снапшотах: `DecisionRecord`/датасет и журнал
  решений хранят контекст и путь решения (`rule`/`llm`/`supervisor`);
  `--regression` и `replay_payload` повторяют решение на тех же входах.
- Дашборд: `/api/orders` при включённой БД отдаёт журнал ордеров вместо
  live-запросов к брокеру, добавлен `/api/equity` (кривая эквити/PnL).
- `docker-compose.yml`: сервис `postgres:16-alpine` с healthcheck и томом
  `postgres_data`, `DATABASE_URL` у `bot`; `.gitignore` — `data/state/`.
- Тесты: `mb-store` (дедуп новостей, roundtrip журнала, форвард-доходности и
  лейблер, экспорт меток), `mb-config` (`[db]`), `mb-execution` (backend
  состояния и миграция JSON), `mb-runtime` (журнал тика, персист новостей,
  replay снапшота), `mb-api` (история ордеров из стора).

#### LLM-шлюз: OpenAI-совместимый транспорт (план 09, этап E)
- Новый контракт `ChatProvider` в `llm-pipeline`: `ChatRequest`
  (сообщения, `response_format` Text/JsonObject/JsonSchema, temperature,
  max_tokens, обязательный таймаут в запросе), `ChatResponse` (контент,
  отделённый `reasoning_content`, токены, латентность, фактическая модель),
  `LlmError` (Timeout / RateLimited с Retry-After / Server / BadResponse /
  Network). Типы `ollama_rs` больше не выходят из крейта; старые
  `LlmProvider`/`LlmQuery`/`OllamaQuery` удалены.
- `OpenAiCompatibleProvider` — один транспорт для llama.cpp, z.ai и
  OpenRouter: Bearer из env, `response_format` по возможностям модели
  (схема деградирует в json_object), 429 с `Retry-After`, 5xx с
  backoff + jitter, вырезание `<think>…</think>` до `extract_json_block`.
- Конфиг `[llm]`: именованные провайдеры и роли (decision / sentiment /
  research) с порядком fallback; `ChainedProvider` с breaker'ом (три
  неудачи подряд — cooldown 30 с). `allow_cloud` — явное согласие на
  облачный эндпоинт (в промпте решения состояние портфеля); без него
  конфиг не валидируется. Ключи только через env (`api_key_env`).
- Выключатель `LLM_DISABLED=1` / `[llm].enabled = false`: транспорт не
  строится, AI-аккаунты уходят в rule-based, research выключен, при
  старте WARN перечисляет затронутые аккаунты. Легаси `llm_config`
  продолжает работать как провайдер `ollama` для всех ролей; `[llm]`
  при наличии имеет приоритет.
- Токен-гейт research берёт `usage` из ответа провайдера вместо оценки
  «4 символа = токен», когда транспорт его отдаёт.
- `--llm <provider>` для `--regression`: оценка провайдера на одном
  датасете — совпадение действий, доля брака JSON, p50/p95 латентности,
  токены и стоимость на решение (`LLM_COST_PER_1M_TOKENS`); замеры
  снимает `MeteredChatProvider`.
- Python-разметка (`collect.py`) переведена на тот же OpenAI-интерфейс:
  `LLM_BASE_URL`/`LLM_API_KEY`/`LLM_MODEL` через env; Ollama `/v1`
  работает без изменений.
- compose: сервис `llamacpp` (`llama-server --hf-repo … --alias
  fin-expert`, одна GPU, ограниченный KV-кэш, репозиторий GGUF — через
  `LLAMACPP_HF_REPO` в .env).
- Тесты на самописном HTTP-стабе: успех (формы ответов GLM и OpenRouter),
  429, устойчивый 5xx, таймаут, обрезанный ответ, деградация схемы;
  цепочка: fallback, breaker, пустая цепочка; замерщик.

#### Слои крейтов и наблюдаемость (план 09, этап D)
- `mb-config` — лист: `PerplexicaConfig`/`ModelConfig` (из `mb-mcp`) и
  `ResearchGraphConfig` (из `mb-research`) переехали в него; старые модули
  реэкспортируют, пути потребителей не изменились.
- Сеточный движок (`GridStrategy`/`GridExecutor`/`GridBot`) переехал из
  `mb-strategy` в `mb-execution::grid`; `GridLevel`/`GridState`/`OrderSide` и
  `TradingCalendar` стали типами `mb-core`. В `mb-strategy` остался чистый
  расчёт сигналов: `mb-broker` — dev-зависимость (MockBroker в тестах),
  `mb-execution` и SDK-крейт убраны.
- Проверка слоёв в тестах: `mb-config/tests/layering.rs` парсит
  `[dependencies]` всех крейтов и падает при нарушении целевой формы
  (листья `mb-core`/`mb-config`/`mb-store`/`llm-pipeline`/`mb-ml`;
  `mb-strategy` без `mb-execution`/`mb-broker`).
- Инжектируемый `Clock` (`mb-core`): `SystemClock` в проде, `FixedClock`
  в тестах. Якорь дневного убытка (AI-цикл и сетка) ведёт себя по MSK-полуночи
  (21:00 UTC), сессионный гейт и `opened_at` читают часы — граничные тесты
  проходят ровно через 21:00 UTC и 18:44/18:45 MSK.
- `mb-analysis`: HTTP-вызовы за трейтами `RssFetcher` и `MoexFetcher`
  (прод-имплементации на прежнем reqwest-клиенте); разбор RSS и расчёт
  мультипликаторов — чистые функции; тесты подают canned-тела без сети.
- `tracing`: LogRouter остаётся единственным `log`-логгером и сам
  пробрасывает записи в `tracing`; сабскрайбер пишет поток JSONL в
  `TRACING_FILE` (`data/tracing.jsonl` по умолчанию, детализация —
  `TRACING_FILTER`). Каждое решение emits structured event с `account_id`,
  `ticker`, `decision_id` (id строки журнала), действием, уверенностью и
  путём; сетка — те же поля для каждого выставленного уровня.
- Метрики на health-сервере: `BotMetrics` (длительность тика, латентность
  внешних вызовов по провайдеру с p50/p95 — `broker/<call>`,
  `llm/decision`, `llm/supervisor_decide`, `rss/fetch` — решения по
  действиям, последняя эквити); эндпоинты `/metrics` и `/api/metrics`.
- Задачи дашборда и health-сервера под супервизией: падение рестартует
  задачу с backoff (удвоение до 30 с, долгоживущий рестарт — с 1 с) и
  ERROR в лог.
- Сквозной тест: momentum-Buy проходит путь свечи → сигнал → решение →
  MOEX-гейт (замороженные часы) → ордер на MockBroker → позиция в трекере
  со стопами SL/TP, следующий тик держит, а не докупает.

#### `use_llm` по умолчанию — `false`
- Умолчание `ai_config.use_llm` было `true` в коде и `false` в документации
  (ru/en). Теперь код соответствует документации и правилу тика «LLM only when
  opted in»: LLM включается только явным `"use_llm": true` (решение владельца
  2026-12-23).
- **Изменение поведения.** Затронуты только `ai`-аккаунты, у которых есть
  `ai_config` без поля `use_llm`, при заданном глобальном `llm_config`: они
  переходят с LLM-решений на rule-based. Чтобы оставить LLM, поставьте
  `"use_llm": true`. Аккаунты с явным флагом и аккаунты без `ai_config` не
  меняются.
- Следствие для лока ИИ: `ai_config` с одним `min_confidence` или
  `memory_path` теперь допустим для любой стратегии — умолчание больше не
  включает LLM, и сообщение валидации про «defaults to true» убрано.
- При старте для каждого `ai`-аккаунта пишется фактический режим решений
  (`Decisions: LLM (use_llm)` / `rule-based (...)` / `supervisor ensemble ...`) —
  `decision_path` в `mb-runtime`.
- Тесты: `use_llm_is_off_unless_set`, `bare_ai_config_suits_a_price_only_strategy`
  (`mb-config`), `decision_path::names_the_effective_mode` (`mb-runtime`).

#### Лок ИИ по стратегии (план 09, этап B)
- ИИ-входы (новости и сентимент, фундаментал, research, LLM) — свойство типа
  стратегии, а не набор флагов: `StrategyType::uses_ai_inputs` (`mb-config`)
  равно `true` только для `ai`.
- `TradingConfig::validate` отвергает `ai_config` с `use_llm: true`,
  `use_perplexica: true` или `decision_mode: "supervisor"` на любой другой
  стратегии (`grid`, `interval`, `momentum`, `mean_reversion`, `multi`) — все
  проблемы списком. Такие флаги раньше молча игнорировались решением.
- **Изменение поведения.** Конфиг, где у rule-стратегии стоят эти флаги,
  перестаёт загружаться. Миграция: уберите их из `ai_config` или выставите
  `false` / `"agent"`.
- Тик rule-стратегий больше не запрашивает новости, LLM-сентимент,
  фундаментал и Perplexica (`ai_inputs_for` в `mb-runtime`), что бы ни было
  включено у других аккаунтов: решение их не читало, а латентностью платило.
  `check_news`/`fundamental_analysis` на таких стратегиях теперь описывают
  только дашборд и до медленного прохода (этап B плана 09) не вычисляются.
- При старте — одна строка INFO на аккаунт: ценовой стратегии — что ИИ-входы
  для неё не запрашиваются, `ai` — фактический режим решений.
- Тесты: `mb-config` (валидация, serde-умолчание `use_llm`), `mb-runtime`
  (тик `momentum`/`ai` через `run_ai_account` + `MockBroker`).

#### Крейт `llm-pipeline` выделен из `trader-bot`
- Транспорт и парсинг LLM (`OllamaProvider`, trait `LlmProvider`,
  `extract_json_block`) переехали в workspace-крейт
  `crates/llm-pipeline` — направление зависимостей теперь
  компилятор-гарантированное (крейт не знает о трейдинге), `trader-bot`
  ре-экспортирует через `trader_bot::mcp::…` для совместимости.
- Из зависимостей `trader-bot` убран `ollama-rs` (переехал в `llm-pipeline`,
  фичи `stream`/`macros`/`tool-implementations` не использовались).

#### `trader-bot` разложен на workspace-крейты
- `crates/mb-core` — доменные типы, trait `Broker`, `RiskManagementConfig`
  (leaf, без зависимостей от бота).
- `crates/mb-ml` — FinBERT ONNX (сессия + горячая перезагрузка).
- `crates/mb-mcp` — MCP-транспорт и Perplexica (`PerplexicaConfig`).
- `crates/mb-analysis` — теханализ, новости/LLM-сентимент, фундаментал, режим.
- `crates/mb-broker` — брокеры T-Invest/Finam/MCP-data/mock и SDK-клиенты
  (`client`: market data, order book, portfolio).
- `crates/mb-research` — `ResearchAgent`, граф плана 08, `ResearchReport`,
  файловый и Redis-сторы, `ResearchGraphConfig`.
- `crates/mb-decision` — `TradingAgent`, supervisor (analyst+risk),
  калибровка, память решений, ансамбль предсказателей.
- `crates/mb-execution` — `PositionManager`/`PositionTracker`, pre-trade
  risk gate, TWAP/VWAP, контракт `ExecutionProvider`.
- Граф зависимостей ациклический: `mb-core` → `mb-ml`/`mb-mcp`/`llm-pipeline`
  → `mb-analysis` → `mb-broker`/`mb-research` → `mb-decision` → `mb-execution`
  → `trader-bot`. В `trader-bot` остались `main`, runtime, стратегии, API и
  конфиг; старые модули (`agent`, `broker`, `provider`, `execution`, `client`)
  — тонкие ре-экспорты, поэтому прежние пути `trader_bot::…` работают.
- `langgraph`/`redis` переехали из `trader-bot` в `mb-research`.

#### Вторая волна: `mb-config`, `mb-strategy`, `mb-api`, `mb-backtest`
- `crates/mb-config` — вся схема конфигурации (`TradingConfig`, `AccountConfig`,
  `StrategyParameters`, `GridConfig`, `AiConfig`, `RiskManagementConfig` re-export,
  `PerplexicaConfig`/`ResearchGraphConfig`). Конфиги стратегий
  (`MomentumConfig`, `MeanReversionConfig`, `IntervalConfig`) переехали сюда же,
  чтобы разорвать цикл «config ↔ strategy»: стратегии импортируют их из
  `mb-config`.
- `crates/mb-strategy` — grid/interval/momentum/mean-reversion/multi/AI,
  торговый календарь и реестр стратегий.
- `crates/mb-api` — Axum-дашборд: статус/портфель/позиции/ордера/решения/анализ,
  pause/resume, bearer-токен и CSRF-проверка, `AnalysisFeed`.
- `crates/mb-backtest` — офлайн-воспроизведение свечей (`ReplayBroker`, `Costs`,
  `run`, CSV I/O).
- Зависимости `trader-bot`: убраны `axum`, `ta`, `futures`, `serde`, `async-trait`;
  остались только рантайм-модули (`main`, `runtime`, `logging`, `error`) и
  ре-экспорты. Финальный граф:
  `mb-core → … → mb-config → mb-strategy → mb-api/mb-backtest → trader-bot`.

#### Третья волна: чистка швов после сплита
- Удалены ре-экспортные шимы `trader-bot/src/{agent,broker,provider,execution,
  core,strategy,config,api}` и `backtest.rs`. Внутренние ссылки переведены
  на `mb_*`-крейты; в `trader-bot` остались только `main`, `runtime`,
  `logging`, `error` и корневые ре-экспорты типов (`trader_bot::TechnicalAnalyzer`
  и т.п.).
- Убрано ребро `mb-decision → mb-broker`: `DecisionContext.candles` и
  `PredictionContext.candles` теперь `Vec<mb_core::Candle>` вместо
  `mb_broker::client::order_book::OrderBookLevel`; z-score читает `close`.
- Удалено поле `[research].checkpoint_db` — оно было мёртвым, пока
  `langgraph` не перейдёт на `sqlx` 0.9+.
- Из `trader-bot` убран `#![allow(async_fn_in_trait)]`: `async fn` в трейтах
  больше не объявляются, trait `LogDestination` синхронный.
- `plans/MIGRATION_STATUS.md` помечен как исторический снапшот (планы 01 и 02
  закрыты), примеры в `docs/{ru,en}/user-guide/broker-setup.md` используют
  `mb_broker::MockBroker`.

#### Инфраструктура запуска (пункт 3)
- **Graceful shutdown по SIGTERM**: вотчер остановки слушает Ctrl+C и SIGTERM
  (`docker stop` / `systemctl stop`), флаг раздаётся циклу аккаунтов и GridBot'ам
  через `watch`; grid-боты успевают снять выставленные ордера.
- **Standalone `/api/health`**: `[dashboard].health_port` поднимает отдельный
  liveness-сервер (`/api/health` и `/health`) даже при `dashboard.enabled = false` —
  для k8s-проб и compose-healthcheck без раскрытия балансов и pause/resume.
- **`Dockerfile` + сервис `bot` в `docker-compose.yml`**: multi-stage сборка
  `trader-bot`, конфиг/модель/данные монтируются томами, `stop_grace_period: 30s`.

#### Четвёртая волна: `mb-runtime`
- `crates/mb-runtime` — `account_runner`, `broker_setup`, `decision_map`,
  `order_execution`, `order_sizing`, `strategy_setup` (~1800 строк). В
  `trader-bot` остались `main.rs` (аргументы, логирование, процессный цикл),
  `logging` и `error`; из зависимостей убраны `t-invest-sdk` и `prost-types`.

#### Контейнер: корректные пути и секреты вне образа
- `docker-compose.yml`: сервис `bot` монтировал `./config`, которого в
  репозитории нет (Docker создавал пустой каталог, и бот падал на загрузке
  конфига). Теперь монтируется `./trader-bot/config`; `./data` по-прежнему
  общий том под `memory_path`/`research_dir`/`LOG_FILE`.
- `.dockerignore`: `trader-bot/config/`, `trader-bot/data/` и `data/` не
  попадают в контекст сборки — `account.json` с токенами не становится слоем.
- Dockerfile: обе стадии на Debian trixie (`rust:1-slim-trixie` →
  `debian:trixie-slim`, glibc 2.41). Bookworm не годится: предсобранный
  ONNX Runtime из `ort-sys` ссылается на символы glibc 2.38+
  (`__isoc23_strtoull`), и линковка падает. В builder добавлен `g++`
  (транзитивная зависимость собирает C++ через cc-rs), в рантайм —
  `libssl3t64` (имя пакета в trixie).

#### Наблюдаемость research в дашборде
- `GET /api/research/metrics` — счётчики `ResearchMetrics`: запуски, пустые
  отчёты и их доля, отданные устаревшие отчёты, сбои фоновых обновлений,
  плюс пороги WARN, чтобы правило алерта совпадало с логгером. При
  выключенном Perplexica отвечает `enabled: false`, а не нулями.
- На странице дашборда — карточки «Research runs / Empty reports / Refresh
  failures»; доля пустых и сбои подсвечиваются по тем же порогам.
- `AppState.research_metrics` — `Option<Arc<ResearchMetrics>>`; `mb-api`
  получил зависимость `mb-research` (цикла нет).

#### CLI: справка и версия
- `--help`/`-h` и `--version`/`-V` работают до загрузки конфига и
  инициализации логгера: бот больше не пытается стартовать на `--help`.
  В справке перечислены все офлайн-флаги (`--replay`, `--export-candles`,
  `--export-decisions`, `--regression`) и переменные окружения.

#### План 08: экспорт решений и регрессионный прогон
- `--export-decisions <out.jsonl>` — память решений всех аккаунтов в JSONL:
  тикер, действие, уверенность, цены, PnL/R, провайдер, исход и текст
  research. `DecisionRecord` получил `research_text` (`#[serde(default)]`,
  старые файлы читаются), `TradingDecision` несёт его из контекста.
- `--regression <dataset.jsonl>` — прогон текущей версии промпта/research по
  датасету: доля совпавших действий и win-rate по совпавшим сделкам; отчёт
  печатается, `--regression-json <path>` сохраняет его в JSON. Без SaaS.
- `mb_decision::dataset` — `DatasetRecord`, `export_jsonl`/`read_jsonl`,
  `replay` + `RegressionReport` с тестами (roundtrip, старые записи,
  форматирование отчёта).

#### План 08: ретраи, корреляция запусков и неблокирующий refresh
- **Ретраи с backoff**: `[perplexica].retry_attempts` (по умолчанию 3) и
  `retry_backoff_ms` (500 мс, удвоение до 8 с) для трёх поисков, поиска и
  синтеза в графе. Упавший источник больше не обнуляет весь research-раунд.
- **Correlation id**: каждый запуск получает `res-<тикер>-<hex>` в логах и в
  `report.ext.research.run_id`; по нему связываются шаги графа и решение.
- **Метрики в логах** (`mb_research::ResearchMetrics`): доля пустых отчётов
  (WARN при >20% после 10 запусков), отдача устаревшего отчёта (WARN, если
  возраст >2× порога refresh) и неудачные фоновые обновления. Сводка
  печатается при shutdown.
- **Этап 2 — неблокирующее обновление**: устаревший отчёт и в файловом
  `ResearchStore`, и в Redis-сторе отдаётся сразу, а обновление уходит в
  `tokio::spawn` (один refresh на тикер, дедуп по in-flight набору). Тик
  больше не ждёт Perplexica/Ollama.
- Удалён отладочный `eprintln!` из `ResearchGraph::run`.

#### План 08: чекпоинты без SQLite (безопасность зависимостей)
- `langgraph` 0.2.5 с feature `sqlite` притягивает `sqlx` 0.8 →
  bundled `libsqlite3-sys` 0.30 (RUSTSEC-2026-0459) и `rsa` 0.9
  (RUSTSEC-2023-0071), исправленных версий у `sqlx` 0.8 нет. Feature отключён,
  граф использует `InMemorySaver`; поле `[research].checkpoint_db` удалено
  до перехода `langgraph` на `sqlx` 0.9+. `cargo audit` снова 0 уязвимостей
  (407 зависимостей вместо 472).

#### Аналитические data-инструменты вместо MCP-трейдинга
- Finam: владелец подтвердил — управление счётом через MCP недоступно.
  Order-placement код удалён, `FinamMcpBroker` → `FinamMcpData`
  (candles/quotes/book/account info), подключён к `get_candles_for_analysis`
  как источник свечей для аккаунтов без SDK. `broker: "finam_mcp"` отклоняется
  в `broker_setup` (торговля — `broker: "finam"` REST).
- T-Invest: аналогично — `TInvestMcpBroker` → `TInvestMcpData`
  (`invest_get_candles`/`get_market_values`/`get_orderbook`),
  `broker: "t_invest_mcp"` отклоняется (торговля — `broker: "tinkoff"` gRPC SDK).
- Каскад свечей в `get_candles_for_analysis`: SDK → T-Invest MCP → Finam MCP →
  skip TA; чинит «No SDK for candle data — skipping TA» для mock/finam аккаунтов.

#### Исправления безопасности и зависимости
- `cargo audit`: 17 уязвимостей → 0 (`rmcp` 3.13, `quick-xml` 0.41, `ort` rc.15,
  `tokio`/`rustls`/`serde_json`/`h2` — свежие).
- `t-invest-sdk` 0.17.0 → 0.18.0.
- План 08: этапы 0–1 выполнены (контракт `ResearchReport`, граф `langgraph`
  0.2.5 in-process, Redis-хранилище отчётов, токен-гейт).

### Исправлено

#### README: пример конфига и описания стратегий
- Пример `account.json` не загружался (не хватало обязательных полей
  `analysis_config`, `quantity_limit`, `risk_management`), а риски были
  записаны долями вместо процентов (`max_loss_pct: 0.05` — это 0.05 %).
  Теперь пример проверяется тестом `readme_config_example`.
- Описания стратегий обещали Interval «новостной фон», Momentum — «LLM для
  подтверждения»; в коде этого нет — описания приведены к коду, добавлены
  `multi` и правило «ИИ — только для стратегии `ai`».

## [Unreleased] - 2026-07-31

### Добавлено

#### Торговый календарь MOEX
- **`trader-bot/src/strategy/trading_calendar.rs`** - `TradingCalendar`:
  проверка торговых часов MOEX (10:00–18:45 МСК), выходных и праздников.
  Гейт перед каждым ордером в `run_ai_account` и в цикле `GridBot` -
  бот больше не шлёт ордера 24/7.

#### Broker-side Stop-Loss / Take-Profit
- `StopOrderRequest` / `StopOrderKind` в `core::types`, метод
  `place_stop_order` в `Broker` trait (дефолт - error для брокеров без поддержки).
- Реализация для Tinkoff (`stop_orders().post_stop_order`) и
  `PositionManager::place_stop_order`. SL/TP теперь ставятся на стороне
  брокера и переживают рестарт бота (раньше только логировались, `// Stop loss via separate order`).
- `TradingExecutor::execute_decision` и `execute_via_broker` в `main.rs`
  выставляют SL/TP через брокер, с in-memory fallback в трекере при ошибке.

#### Crash recovery для Grid
- `GridExecutor` хранит mapping `level_index → order_id`.
  `cancel_order_by_level` и `stop_grid` теперь реально отменяют ордера
  в брокере (раньше TODO/no-op → orphan orders).

#### Конфигурация и документация
- `trader-bot/config/account.example.json` - шаблон конфига (раньше собирали из README).
- `models/finbert/MODEL_CARD.md` - карточка ONNX-модели.
- `training/requirements.lock.txt` - pinned-compatible версии Python-зависимостей.

### Изменено

#### Качество и корректность
- **Rate limiter Tinkoff** - `try_acquire` теперь корректно обновляет
  `last_refill` при каждом успешном acquire (баг: обновлялся только при пустом
  бакете → лимит не работал как token-bucket).
- **`get_orders` (Tinkoff, PositionManager)** - маппинг реального направления
  и статуса исполнения из ответа брокера вместо хардкода `Buy`/`New`.
- **`win_rate` метрика** - теперь обновляется в `record_execution`
  (раньше всегда `0.0` в `/metrics`).
- **`analyze_batch` FinBERT** - конкурентный `spawn_blocking` + `try_join_all`
  вместо последовательного цикла (async runtime больше не блокируется).
- **Дубли order placement** - общий `build_post_order_request` в `PositionManager`.
- **Дубли key-event extraction** - общий модуль `analysis::key_events`
  (заменил копии в `news.rs` и `finbert.rs`).

#### Python-пайплайн
- `collect.py` - `ET.fromstring` обёрнут в try/except (malformed RSS больше не
  валит весь сбор); rate-limiting (`inter_feed_delay_sec`) между RSS-фидами.
- `export_onnx.py` - сохраняет tokenizer рядом с ONNX + `MANIFEST.json` с SHA-256
  чексуммами (раньше tokenizer не экспортировался).
- `train.py` - метрики расширены: Cohen's kappa, ECE (калибровка), per-class F1.

#### Инфра
- `.gitignore` - убран `trader-bot/Cargo.lock` (бинарник должен коммитить lock).

### Исправлено
- Опечатка `creditional` → `credential` в `README.md` и `GRID_BOT.md`
  (задокументированный конфиг не парсился serde).

---

## [0.3.0] - 2026-07-21

### Добавлено

#### FinBERT SFT (Supervised Fine-Tuning)
- **`training/finbert_sft/`** - Python-пайплайн для дообучения FinBERT
  - `dataset.py` - загрузка Financial PhraseBank (3 класса sentiment)
  - `model.py` - загрузка ProsusAI/finbert с classification head
  - `train.py` - SFT: HuggingFace Trainer, FP16, early stopping, eval по F1
  - `evaluate.py` - classification report, confusion matrix
  - `export_onnx.py` - torch.onnx.export → model.onnx с dynamic axes
  - `config.yaml` - все гиперпараметры обучения

- **`trader-bot/src/ml_inference/`** - ONNX-инференс в Rust
  - `session.rs` - `OrtSessionPool` с hot-reload через `notify`
  - `nlp.rs` - FinBERT inference: tokenization → ONNX → softmax → sentiment

- **`models/finbert/`** - директория для ONNX-артефактов (gitignored)

#### Новые зависимости
- `ort`, `ndarray`, `tokenizers` - ONNX Runtime для Rust
- `arc-swap` - lock-free чтение модели (hot-reload)
- `notify` - отслеживание изменений model.onnx

### Изменено

#### Архитектура проекта (3-слойная)
- **Layer 1**: Real-Time Trading (Rust, Tokio, ORT)
- **Layer 2**: Near-Real-Time Context (Perplexica → Redis)
- **Layer 3**: Offline Training (Python, PyTorch → ONNX)

#### Документация
- **README.md** - обновлена архитектура, добавлен раздел FinBERT SFT
- **docs/OVERVIEW.md** - обновлена структура проекта

---

## [0.2.0] - 2026-02-22

### Добавлено

#### Grid Trading Bot
- **GridStrategy**: Расчет уровней сетки с равномерным шагом
  - Автоматическое разделение на buy/sell уровни
  - Поддержка custom grid ratio (соотношение buy/sell)
  - Методы для перебалансировки сетки

- **GridExecutor**: Исполнитель ордеров для Grid стратегии
  - Инициализация сетки ордеров
  - Размещение лимитных ордеров на уровнях
  - Перебалансировка при изменении цены на 2%+
  - Обработка исполнения ордеров (размещение противоположного)
  - Корректная остановка с отменой ордеров

- **GridBot**: Основной цикл Grid бота
  - Автоматический запуск из конфигурации
  - Периодическая перебалансировка
  - Мониторинг цены через MarketDataService
  - Запуск в отдельных tokio задачах

#### Конфигурация
- Новый тип стратегии: `StrategyType::Grid`
- `GridConfig`: Конфигурация Grid стратегии
  - `lower_price` / `upper_price` - диапазон цен
  - `grid_levels` - количество уровней
  - `order_size` - размер ордера в лотах
  - `grid_ratio` - соотношение buy/sell (0.5 = 50/50)

- Пример конфигурации для SBER Grid бота в `account.json`

#### Интеграция
- Автоматический запуск Grid ботов для аккаунтов с `strategy: "grid"`
- Параллельная работа с обычными AI-стратегиями
- Поддержка нескольких Grid ботов одновременно

#### Документация
- **GRID_BOT.md**: Полная документация по Grid боту
  - Принцип работы с диаграммой
  - Примеры конфигурации
  - Параметры GridConfig
  - Рекомендации по выбору диапазона
  - Управление рисками
  - Troubleshooting

- **README.md**: Обновленная документация проекта
  - Оглавление
  - Быстрый старт
  - Примеры использования
  - API и интеграции

### Изменено

#### Структура проекта
- `trader-bot/src/strategy/grid.rs` - Grid стратегия
- `trader-bot/src/strategy/grid_executor.rs` - Исполнитель
- `trader-bot/src/strategy/grid_bot.rs` - Основной цикл
- `trader-bot/src/config/data.rs` - Конфигурация

#### Зависимости
- Обновлены импорты в `trader-bot/src/main.rs`
- Добавлен `MarketDataService::sdk_clone()` для Grid бота

### Исправлено

- Ошибки времени жизни в `GridStrategy::get_level_by_index()`
- Проблемы с заимствованием в `GridExecutor::on_order_filled()`
- Экспорты модулей в `strategy/mod.rs`

---

## [0.1.5] - 2026-02-22

### Добавлено

#### NewsLLMService
- LLM-анализ тональности новостей
- Пакетный анализ с выделением ключевых событий
- Определение рисков и возможностей
- Интеграция с Ollama (fin-expert)

#### Улучшения анализа
- Конвертация Sentiment между модулями
- Обогащенный результат анализа новостей
- Логирование резюме от LLM

### Изменено

#### mcp-client
- Добавлен `Clone` для `OllamaProvider`
- Сохранение host/port в структуре

#### main.rs
- Двухуровневый анализ новостей (сбор + LLM)
-Fallback на rule-based при ошибке LLM

---

## [0.1.4] - 2026-02-21

### Добавлено

#### MarketDataService
- `get_historical_candles()` - получение свечей из API
- `get_5min_candles()` - 5-минутные свечи
- `get_last_price()` - текущая цена
- Конвертация HistoricCandle → Candle

#### PortfolioService
- `get_accounts()` - список счетов
- `get_portfolio()` - текущий портфель
- `get_available_balance()` - доступный баланс
- `get_position()` - позиция по инструменту

#### FundamentalDataService
- Загрузка фундаментальных данных
- Пример данных для Т-Технологии
- Отраслевые средние значения

### Изменено

#### main.rs
- Интеграция MarketDataService для данных
- Интеграция PortfolioService для баланса
- Интеграция FundamentalDataService для анализа
- Реальное исполнение ордеров с расчетом лотов

#### TradingExecutor
- Расчет количества лотов от баланса
- Логирование исполнения решений

---

## [0.1.3] - 2026-02-20

### Добавлено

#### Технический анализ
- RSI (Relative Strength Index)
- MACD (Moving Average Convergence Divergence)
- Bollinger Bands
- Уровни поддержки и сопротивления
- Анализ объема

#### NewsAnalyzer
- Сбор новостей из источников
- Анализ тональности
- Выделение ключевых событий

#### FundamentalAnalyzer
- Valuation_metrics (P/E, PEG, P/B)
- Profitability metrics (ROE, маржинальность)
- Financial health (D/E, Current Ratio)
- Growth metrics (рост выручки/прибыли)
- Company Rating (Excellent/Good/Fair/Poor/VeryPoor)

### Изменено

#### TradingAgent
- `make_decision()` - LLM-решение
- `make_rule_based_decision()` - rule-based решение
- Расчет позиции с учетом рисков

---

## [0.1.2] - 2026-02-19

### Добавлено

#### MCP Client
- `LLMProvider` trait
- `OllamaProvider` implementation
- Интеграция с ollama-rs

#### Конфигурация
- `account.json` с примерами инструментов
- Поддержка LLM config
- Risk management config

### Изменено

#### Структура проекта
- Workspace с mcp-client и trader-bot
- Модульная архитектура

---

## [0.1.1] - 2026-02-18

### Добавлено

- Базовая структура проекта
- Tinkoff Invest SDK интеграция
- Market data streaming
- Ollama Docker container

---

## [0.1.0] - 2026-02-17

### Добавлено

- Initial проект
- Rust workspace
- Docker compose для Ollama
