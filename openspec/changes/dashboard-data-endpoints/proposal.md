# Proposal

## Why

Спека `api/dashboard` требует эндпоинты данных, которых в реализации нет: `/api/positions`,
`/api/orders`, `/api/decisions` и analysis-роут ни разу не реализовывался (проверено по git-истории:
роуты не существовали ни в одной ревизии). Дашборд показывает статус, агрегированный портфель,
списки стратегий и брокеров — но не даёт увидеть открытые позиции по каждому брокеру, активные
заявки, последние решения агента и текущий разбор анализа (теханализ, сентимент, разбивку по
провайдерам). Это закрытый пункт «Monitoring: dashboard показывает provider weights/signals» из
`plans/MIGRATION_STATUS.md` и прямой разрыв между спекой и кодом.

## What Changes

- `GET /api/positions` — позиции всех брокеров в одной выдаче (instrument, quantity, avg price,
  current price, pnl, pnl_pct, total_value) с ярлыком `broker/name` источника.
- `GET /api/orders` — активные заявки всех брокеров через `Broker::get_orders` (order_id,
  instrument, action, quantity, filled_quantity, status, price, created_at).
- `GET /api/decisions` — последние решения из `DecisionMemory` всех агентов (ticker, action,
  confidence, rationale, provider, timestamp), объединённые и отсортированные по времени.
- `GET /api/analysis` — последний сниппет анализа на тикер: цена/режим рынка, теханализ (тренд,
  RSI, MACD, рекомендация), новостной сентимент, фундаментал и решение с обоснованием. Раннер
  публикует сниппет каждый тик в общий `AnalysisFeed`; дашборд только читает его.
- Неизвестный маршрут отвечает JSON `404` вместо пустого текста axum.
- Страница дашборда получает таблицы Positions, Orders, Decisions, Analysis.

Не меняется: аутентификация (`DASHBOARD_TOKEN`/Origin), pause/resume, `/api/portfolio`,
`/api/status`, стратегия/агент пайплайн, grid-боты (они не публикуют сниппеты анализа).

## Capabilities

### New Capabilities

(нет)

### Modified Capabilities

- `api/dashboard`: уточнены маршруты и форматы ответов данных (positions/orders/decisions),
  добавлены сценарии для analysis-фида и JSON 404, сценарий частичного ответа при недоступном
  брокере.

## Impact

- `trader-bot/src/api/mod.rs` — `AppState` (+ память решений агентов, `AnalysisFeed`), роуты,
  JSON-fallback для 404.
- `trader-bot/src/api/routes/dashboard.rs` — новые хендлеры и DTO, разделы на HTML-странице.
- `trader-bot/src/runtime/account_runner.rs` — публикация сниппета анализа после расчёта решения.
- `trader-bot/src/main.rs` — сборка `AppState` с Arc-ами памяти решений и фида.
- Тесты: чистые функции слияния/сборки ответов покрываются unit-тестами по образцу существующих.
