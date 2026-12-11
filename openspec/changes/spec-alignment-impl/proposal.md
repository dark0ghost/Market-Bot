# Proposal

## Why

Аудит соответствия `openspec/specs/` ↔ код (2026-12-11) нашёл 9 разрывов высокой и 9 средней
достоверности: требования уже записаны в спеках, но реализация им не следует. Спеки — контракт,
поэтому правится код, а не спеки. Плюс обновление `t-invest-sdk` 0.17.0 → 0.18.0.

## What Changes

- **Агенты**: Platt-калибровка per-provider в `PredictionTracker` (фит по log-loss, passthrough
  при нехватке данных), супервайзер применяет калибровку к confidence; `RiskAgent::assess`
  дополняется проверками max-loss/balance-reserve/win-rate с покомпонентным разбором и clamping
  score в [0,1]; супервайзер проверяет исполнимость (Buy без баланса / Sell без позиции);
  `AnalystProposal` получает per-predictor breakdown, LLM-промпт — few-shot из `DecisionMemory`.
- **Стратегии**: `momentum` переписан на MA-crossover + RSI + MACD (`MomentumConfig`); в
  `mean_reversion` добавлены RSI-фильтр и z-score (`MeanReversionConfig`); `interval`
  переписан на исполнение по расписанию (`IntervalConfig`: interval_seconds/action/quantity/
  order_type, monotonic-время, календарь MOEX с переносом на открытие сессии); `multi` —
  health-monitoring суб-стратегий (отключение после серии ошибок + перераспределение весов).
- **core**: `OrderType` получает `Stop`/`StopLimit`; `OrderResponse.commission`; `BrokerKind::Finam`.
- **mock-брокер**: сценарии (серия цен, режимы исполнения immediate/delayed/partial, инжекция
  ошибок, детерминированный seed, настраиваемый спред, виртуальное время), отложенные лимитки
  с заполнением при пересечении цены, стоп-заявки с триггером.
- **Мелкие**: per-ticker win-rate и confidence-bins в `DecisionMemory`; фильтр `get_orders`
  по инструменту в finam/mock; `client_order_id` не затирается в position_manager; LLM не
  вызывается без `use_llm`/`llm_config`; статус дашборда дополняется полями спеки; grid —
  противоположная заявка на соседнем уровне и рецентринг при выходе за границы сетки.

Не входит (осознанно, с причинами): grid через `Broker`-trait вместо прямого SDK
(архитектурный рефакторинг уровня отдельного плана), pairs-стат-арб (нужен источник
корреляций), переименование `TimeHorizon` (ломает сериализацию при равной семантике).

## Capabilities

Новых/изменяемых требований нет — реализуются существующие (`skip_specs: true`).

## Impact

- `trader-bot/src/`: `agent/calibration.rs`, `agent/multi_agent.rs`, `agent/memory.rs`,
  `strategy/{momentum,mean_reversion,interval,multi}.rs`, `broker/{mock,finam}.rs`,
  `core/types.rs`, `provider/prediction/*`, `runtime/{strategy_setup,account_runner}.rs`,
  `execution/position_manager.rs`, `strategy/grid_executor.rs`, `api/routes/dashboard.rs`.
- Конфиг: `StrategyParameters` + `momentum_config`/`mean_reversion_config`/`interval_config`
  (serde default — обратная совместимость с существующим `account.json`).
- Зависимость: `t-invest-sdk 0.18.0`.
