# Tasks

## 1. Тип стратегии как источник правды (mb-config)

- [x] 1.1 Добавить у типа стратегии признак «читает ИИ-входы» (`true` только для `ai`) и имя для
  сообщений; проверить тестом `only_the_ai_strategy_reads_ai_inputs`
- [x] 1.2 Сменить умолчание `use_llm` на `false` (serde-умолчание и `Default`); проверить
  тестом `use_llm_is_off_unless_set` — умолчание и разбор JSON без поля
- [x] 1.3 В валидации конфига отвергать `use_llm = true`, `use_perplexica = true` и
  `decision_mode = "supervisor"` на стратегиях кроме `ai`, все проблемы списком; проверить
  тестом `ai_flags_on_a_price_only_strategy_are_rejected` (`momentum` + `use_llm`,
  `grid` + `use_perplexica`, `interval` + supervisor)
- [x] 1.4 Проверить, что `ai` сохраняет все флаги, а `ai_config` без них валиден для любой
  стратегии: тесты `ai_strategy_keeps_every_ai_flag`, `price_only_strategy_keeps_the_rest_of_ai_config`,
  `bare_ai_config_suits_a_price_only_strategy`

## 2. Гейт в тике и стартовый лог (mb-runtime, trader-bot)

- [x] 2.1 Ввести признаки ИИ-входов на тик (новости, фундаментал, research), вычисляемые из типа
  стратегии и флагов инструмента; проверить тестом `ai_inputs_follow_the_strategy_type`
- [x] 2.2 В тике запрашивать новости, фундаментал и research только по этим признакам;
  проверить тик-тестами `price_only_tick_skips_the_news_pass` и `ai_tick_runs_the_news_pass`
  (тик через рантайм аккаунта с мок-брокером)
- [x] 2.3 Писать при старте фактический режим решений на аккаунт (LLM / rule-based / ансамбль
  или «решает по цене»); проверить тестом `decision_path::names_the_effective_mode`

## 3. Документация

- [x] 3.1 README: переписать описания `interval`, `momentum`, `mean_reversion` по коду, добавить
  `multi` и правило «ИИ — только для стратегии `ai`»; поправить пример конфига (обязательные
  поля, проценты вместо долей, `interval_config`); проверить тестом `readme_config_example_is_valid`
- [x] 3.2 В `docs/ru|en/strategies/ai-strategy.md` добавить заметку, что `ai_config` относится
  только к стратегии `ai`; в `AGENTS.md` — строку «AI inputs» в конвенциях; проверить, что в
  README и `docs/` не осталось обещаний «новостного фона» у Interval и «LLM для подтверждения»
  у Momentum (поиск по репозиторию)
- [x] 3.3 CHANGELOG: записи о локе и об умолчании `use_llm` с миграцией; план 09 — отметки о
  реализации и решениях владельца; проверить, что оба файла упоминают оба BREAKING-изменения

## 4. Интеграционная проверка

- [x] 4.1 `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features
  -- -D warnings`, `cargo test --workspace --all-features` — зелёные
- [x] 4.2 Проверка мутацией: при сломанном гейте падают `ai_inputs_follow_the_strategy_type` и
  `price_only_tick_skips_the_news_pass`, а `ai_tick_runs_the_news_pass` остаётся зелёным

## Workflow follow-up

- Применить изменение: сверить каждый пункт с кодом и отметить выполненные.
- Архивировать после проверки и убедиться, что дельты попали в основные спеки
  `config/trading-config` и `strategy/ai`.
