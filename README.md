# Market Bot - Комплексная торговая система

[![Rust](https://img.shields.io/badge/rust-v1.85+-orange.svg)](https://www.rust-lang.org)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)

AI-powered торговая система для торговли на Московской бирже через Tinkoff Invest API. Система сочетает технический анализ, анализ новостей с LLM и фундаментальный анализ для принятия торговых решений.

## 📋 Оглавление

- [Возможности](#возможности)
- [Архитектура](#архитектура)
- [Быстрый старт](#быстрый-старт)
- [Конфигурация](#конфигурация)
- [Торговые стратегии](#торговые-стратегии)
- [API и интеграции](#api-и-интеграции)
- [Примеры использования](#примеры-использования)
- [Troubleshooting](#troubleshooting)

## 🚀 Возможности

### AI-анализ рынка
- **Технический анализ**: RSI, MACD, Bollinger Bands, уровни поддержки/сопротивления
- **Новостной анализ**: LLM-анализ тональности новостей (Ollama/Finance-Llama-8B)
- **Фундаментальный анализ**: P/E, ROE, D/E, рост выручки и прибыли

### Торговые стратегии
- **Interval Strategy**: Торговля на основе временных интервалов
- **Grid Bot**: Сеточная торговля в боковом тренде
- **Momentum**: Торговля по тренду
- **Mean Reversion**: Возврат к среднему

### Управление рисками
- Расчет размера позиции от баланса
- Stop Loss и Take Profit уровни
- Ограничения на максимальную позицию
- Резервирование баланса

### Интеграции
- **Tinkoff Invest API / T-Invest MCP**: торги на Московской бирже
- **Finam Trade API / Finam MCP**: торги и котировки; MCP — только данные, без торговли
- **Ollama LLM**: локальная языковая модель для анализа
- **Perplexica**: AI-поисковик для анализа компаний и новостей
- **Redis**: хранение research-отчётов и счётчиков токенов

## 🏗 Архитектура

```
Market-Bot/
├── crates/                 # Workspace-библиотеки (ациклический граф)
│   ├── mb-core/            # Доменные типы, трейт Broker, риск-лимиты
│   ├── llm-pipeline/       # Транспорт Ollama и разбор ответов
│   ├── mb-ml/              # ONNX-инференс FinBERT с hot-reload
│   ├── mb-mcp/             # MCP-транспорт + Perplexica (только анализ)
│   ├── mb-analysis/        # Теханализ, новости/LLM-настроения, фундаментал, режимы
│   ├── mb-broker/          # T-Invest, Finam, MCP-фиды данных, mock
│   ├── mb-research/        # ResearchAgent, LangGraph, ResearchReport, Redis-стор
│   ├── mb-decision/        # TradingAgent, supervisor, калибровка, ансамбль, датасет
│   ├── mb-execution/       # Position manager/tracker, risk gate, TWAP/VWAP
│   ├── mb-config/          # Схема конфига: аккаунты, инструменты, стратегии, риск
│   ├── mb-strategy/        # Grid, interval, momentum, mean reversion, multi, AI
│   ├── mb-api/             # Axum-дашборд, health-сервер, лента анализа
│   ├── mb-backtest/        # Офлайн-прогон свечей (broker без заглядывания вперёд)
│   └── mb-runtime/         # Цикл аккаунта, broker/strategy setup, исполнение, сайзинг
├── trader-bot/             # Бинарь: аргументы, логирование, процессный цикл
│   └── config/             # Config files
├── training/               # ML training pipeline
│   └── finbert_sft/        # FinBERT SFT (Supervised Fine-Tuning)
├── models/                 # ONNX model artifacts
│   └── finbert/            # FinBERT ONNX model
├── ollama/                 # Ollama config for LLM
├── Dockerfile              # Multi-stage образ бота
└── docker-compose.yml      # redis, perplexica, ollama, bot
```

### Data Flow

```mermaid
flowchart TB
    subgraph Live["Онлайн-торговля (Rust, в процессе бота)"]
        MD[Свечи + стакан<br/>T-Invest / Finam / MCP] --> IND[Индикаторы, режим рынка]
        NEWS[Новости RSS] --> SENT[FinBERT ONNX / Ollama]
        IND --> DEC
        SENT --> DEC
        RES[ResearchReport] --> DEC
        DEC[Analyst → Supervisor → Risk] --> EXEC[Исполнение: лимит/маркет, стопы]
        EXEC --> BROKER[(Брокер)]
        EXEC --> MEM[(DecisionMemory)]
    end

    subgraph Research["Research (план 08)"]
        PERP[Perplexica REST/MCP] --> AGENT[ResearchAgent / LangGraph]
        OLL[Ollama] --> AGENT
        AGENT --> STORE[(Redis / файлы<br/>ResearchReport)]
        STORE --> RES
    end

    subgraph Offline["Офлайн"]
        MEM -->|--export-decisions| DS[dataset.jsonl]
        DS -->|--regression| DEC
        RSS[Сбор новостей + LLM-разметка] --> SFT[FinBERT SFT<br/>PyTorch → ONNX]
        SFT -->|model.onnx| MODELS[(models/finbert)]
        MODELS -->|hot-reload| SENT
    end
```

## ⚡ Быстрый старт

### 1. Требования

- Rust 1.85+
- Docker (для Ollama)
- Tinkoff Invest токен

### 2. Установка токена

Получите токен: https://www.tbank.ru/invest/settings/

```bash
# Вариант 1: В конфиге
# Отредактируйте trader-bot/config/account.json
{
  "credential": {
    "token": "YOUR_TOKEN_HERE"
  }
}

# Вариант 2: Переменная окружения
export API_TOKEN="YOUR_TOKEN_HERE"
```

### 3. Запуск Ollama (опционально, для LLM-анализа)

```bash
docker compose up -d ollama
```

### 4. Запуск бота

```bash
# Сборка
cargo build -p trader-bot

# Запуск в sandbox режиме
cargo run -p trader-bot

# Запуск с логированием
RUST_LOG=info cargo run -p trader-bot
```

### 5. Офлайн-инструменты

```bash
# Бэктест стратегии по CSV со свечами
cargo run -p trader-bot -- --replay candles.csv

# Выгрузка памяти решений в датасет (JSONL)
cargo run -p trader-bot -- --export-decisions data/decisions.jsonl

# Регрессионный прогон текущего промпта/research по датасету
cargo run -p trader-bot -- --regression data/decisions.jsonl \
  --regression-json data/regression.json
```

## ⚙️ Конфигурация

### Структура config/account.json

```json
{
  "type": "trading_config",
  "credential": { "token": "YOUR_TINKOFF_API_TOKEN" },
  "accounts": [
    {
      "account_id": "main",
      "instruments": [
        {
          "figi": "BBG004730N88",
          "ticker": "SBER",
          "name": "Сбербанк",
          "enabled": true,
          "max_position_pct": 0.15,
          "analysis_config": {
            "check_news": false,
            "technical_analysis": true,
            "fundamental_analysis": false,
            "news_sources": [],
            "technical_indicators": ["rsi", "macd"],
            "fundamental_metrics": []
          }
        }
      ],
      "strategy": {
        "strategy": "interval",
        "parameters": {
          "interval_size": "1h",
          "days_back_to_consider": 30,
          "quantity_limit": 10,
          "check_interval": 60,
          "interval_config": {
            "interval_seconds": 3600,
            "action": "Buy",
            "quantity": 1,
            "order_type": "Market"
          }
        }
      },
      "risk_management": {
        "max_loss_pct": 5.0,
        "take_profit_pct": 10.0,
        "stop_loss_pct": 3.0,
        "max_open_positions": 3,
        "min_balance_reserve": 1000.0
      }
    }
  ],
  "mode": "sandbox",
  "llm_config": {
    "model": "fin-expert",
    "host": "http://localhost",
    "port": 11434
  }
}
```

Полный рабочий пример — [`example/config/account.example.json`](example/config/account.example.json).

Новости, фундаментал и research (Perplexica) — входы только стратегии `ai`. Остальные стратегии решают по цене: для них `check_news` и `fundamental_analysis` на решения не влияют, а `ai_config` с `use_llm: true`, `use_perplexica: true` или `decision_mode: "supervisor"` — ошибка при загрузке конфига.

Состояние рестарта пишется в `state_dir` (`data/state` по умолчанию): открытые позиции с их стоп-ордерами, якорь дневного убытка и книга каждой сетки переживают перезапуск процесса. Ордера на инструменте сетки, которых нет в её книге (например, оставшиеся после сбоя), обрабатывает `grid_config.restart`: `"cancel"` (умолчание, отменить перед установкой сетки) или `"keep"` (оставить и предупредить).

С включённым `[db]` (`db.enabled: true` и `DATABASE_URL` в окружении) состояние, калибровка и история живут в Postgres: миграции применяются при старте. Медленный проход пишет сырые новости (дедуп по GUID/хешу заголовка), сентимент с моделью и версией, а также снапшот сигналов; тик журналирует решения со снимком контекста (решение повторяется на записанном снапшоте), ордера, филлы, эквити и ценовые сэмплы. `PredictionTracker` загружает `calibration_outcomes` при старте и пишет новые исходы; фановый лейблер раз в минуту считает форвард-доходности новостей на горизонтах `1h`/`1d`. Дашборд берёт историю ордеров (`/api/orders`) и кривую эквити (`/api/equity`) из БД вместо live-запросов к брокеру. Без БД (или при недоступности Postgres) бот работает как раньше: состояние в `state_dir`, история в памяти. Выгрузка меток для `training/data_collection/agreement.py`: `trader-bot --export-labels labels.jsonl`. Структурированный поток решений пишется в JSONL (`TRACING_FILE`, по
умолчанию `data/tracing.jsonl`; детализация — `TRACING_FILTER`): каждое решение
несёт `account_id`, `ticker`, `decision_id`. Health-сервер отдаёт метрики
(`длительность тика`, `латентность внешних вызовов по провайдеру`, `решения по
действиям`, `эквити`) на `/metrics`.

Быстрый тик (сверка, филлы, выходы, риск-гейт, ордера) не ждёт медленных источников: новости, сентимент, фундаментал и research для стратегии `ai` считаются медленным проходом по своему расписанию (`slow_pass_interval_secs`, конкурентно по инструментам, `slow_pass_concurrency`) и пишут снапшот, а тик читает его. Снапшот старше `signal_max_age_secs` игнорируется — решение принимается без этого входа. Каждый внешний вызов ограничен таймаутом: брокер (`broker_timeout_secs`), LLM (`llm_config.timeout_secs`), RSS/MOEX/Perplexica и HTTP-клиенты. Liveness — `/api/health`, готовность к торговле (брокеры отвечают, снапшоты не устарели) — `/api/ready` на дашборде.

### Параметры конфигурации

| Параметр | Тип | Описание |
|----------|-----|----------|
| `mode` | string | "sandbox" или "prod" |
| `strategy.strategy` | string | Тип стратегии |
| `risk_management.max_loss_pct` | f64 | Дневной стоп убытка, % от баланса на начало дня (`5.0` = 5 %); `stop_loss_pct` и `take_profit_pct` — тоже проценты |
| `llm_config.model` | string | Модель для LLM-решений и сентимента новостей; использует только стратегия `ai` |
| `state_dir` | string | Каталог состояния рестарта (`data/state` по умолчанию): позиции, стопы, якорь дня, книга сетки |
| `grid_config.restart` | string | Политика для ордеров вне книги сетки: `cancel` (умолчанию) или `keep` |
| `broker_timeout_secs` | u64 | Таймаут одного вызова брокера, сек (по умолчанию 10) |
| `llm_config.timeout_secs` | u64 | Таймаут одного вызова LLM, сек (по умолчанию 120) |
| `signal_max_age_secs` | u64 | Максимальный возраст снапшота медленного прохода, сек (по умолчанию 900) |
| `slow_pass_interval_secs` | u64 | Расписание медленного прохода на аккаунт, сек (по умолчанию 300) |
| `slow_pass_concurrency` | usize | Сколько инструментов медленный проход считает одновременно (по умолчанию 2) |
| `db.enabled` | bool | Включить Postgres-хранилище состояния и истории (по умолчанию `false` — файлы и память) |
| `db.url_env` | string | Имя переменной окружения с URL Postgres (по умолчанию `DATABASE_URL`) |

Секция `[llm]` (план 09, этап E) делает провайдера LLM конфигом, без правки кода:

```json
"llm": {
  "enabled": true,
  "providers": {
    "llamacpp": { "kind": "openai_compatible", "base_url": "http://llamacpp:9931/v1", "model": "fin-expert", "timeout_ms": 5000 },
    "ollama":   { "kind": "ollama", "host": "ollama", "port": 11434, "model": "fin-expert" },
    "zai":      { "kind": "openai_compatible", "base_url": "https://api.z.ai/api/paas/v4", "model": "glm-5.4", "api_key_env": "ZAI_API_KEY", "timeout_ms": 30000, "allow_cloud": true }
  },
  "roles": {
    "decision":  { "use": ["llamacpp", "zai"] },
    "sentiment": { "use": ["llamacpp"] },
    "research":  { "use": ["llamacpp", "zai"] }
  }
}
```

Роли — порядок fallback (`ChainedProvider` с breaker'ом: три неудачи подряд
отключают провайдера на 30 с). Ключи — только через env (`api_key_env`), в
конфиге их нет. Облачный эндпоинт требует явного `allow_cloud: true` — промпт
решения несёт состояние портфеля. Глобальный выключатель: `LLM_DISABLED=1` или
`"enabled": false` — транспорт не строится, AI-аккаунты уходят в rule-based,
research выключен, при старте WARN перечисляет затронутые аккаунты. Легаси
`llm_config {model, host, port}` продолжает работать как провайдер `ollama`
для всех ролей; если задана `[llm]`, она имеет приоритет.

## 📈 Торговые стратегии

### 1. Grid Bot (Сеточная торговля)

Автоматически размещает ордера по ценовой сетке. Эффективен на флэте.

```json
{
  "strategy": "grid",
  "parameters": {
    "grid_config": {
      "lower_price": 250.0,
      "upper_price": 300.0,
      "grid_levels": 11,
      "order_size": 10,
      "grid_ratio": 0.5
    }
  }
}
```

📖 **Подробная документация**: [GRID_BOT.md](./GRID_BOT.md)

### 2. Interval Strategy

Торговля по расписанию: фиксированное действие (покупка или продажа заданного числа лотов, рыночным или лимитным ордером) через равные интервалы, независимо от состояния рынка. Вне торговых часов исполнение откладывается до открытия сессии. Расписание задаёт `interval_config`; без него действует умолчание — покупка 10 лотов раз в час.

```json
{
  "strategy": "interval",
  "parameters": {
    "interval_size": "1h",
    "days_back_to_consider": 30,
    "quantity_limit": 10,
    "check_interval": 60,
    "interval_config": {
      "interval_seconds": 3600,
      "action": "Buy",
      "quantity": 1,
      "order_type": "Market"
    }
  }
}
```

### 3. Momentum

Торговля по тренду: пересечение скользящих средних, подтверждённое RSI. Золотой крест (быстрая выше медленной) — покупка, если RSI ещё не в зоне перекупленности; «смертельный крест» — продажа, если RSI не в зоне перепроданности. При `confirmation_bars > 0` гистограмма MACD должна совпадать с направлением сделки.

### 4. Mean Reversion

Возврат к среднему по Bollinger Bands с подтверждением RSI и фильтром по z-score: закрытие ниже нижней полосы при перепроданности — покупка, выше верхней при перекупленности — продажа. Статистически незначимые движения отсеиваются.

### 5. Multi

Взвешенное голосование rule-based стратегий (`momentum`, `mean_reversion`, `interval`); итог подводит `SignalAggregator`. Веса задаются в `multi_strategies`, по умолчанию все голосуют равноправно.

> **ИИ — только для стратегии `ai`.** Новости, фундаментал и research (Perplexica) — входы одной стратегии `ai`. Стратегии 1–5 решают только по цене: их тик эти данные не запрашивает, даже если они включены у другого аккаунта. Флаги `use_llm: true`, `use_perplexica: true` или `decision_mode: "supervisor"` в `ai_config` такой стратегии — ошибка при загрузке конфига. Нужно решение с участием LLM — это режим `ai`; в режиме `decision_mode: "supervisor"` технический предиктор уже входит в ансамбль.

## 🔌 API и интеграции

### Tinkoff Invest API

- Market Data: Получение котировок и свечей
- Orders: Размещение и отмена заявок
- Portfolio: Мониторинг позиций и баланса
- Instruments: Поиск инструментов по FIGI/тикеру

### Ollama LLM

- Модель: `fin-expert` (на базе Finance-Llama-8B)
- Анализ новостей
- Принятие торговых решений
- Порт: 11435

### Perplexica

AI-поисковая система для глубокого анализа компаний и рынка.

- Поиск информации о компаниях
- Анализ новостей и аналитики
- Поиск рейтингов и целевых цен
- Порт: 3000

📖 **Документация**: [docs/ru/PERPLEXICA.md](./docs/ru/PERPLEXICA.md)

### FinBERT SFT (Supervised Fine-Tuning)

[FinBERT](https://huggingface.co/ProsusAI/finbert) - BERT, дообученный на финансовых текстах (SEC filings, earnings reports). Используется для **анализа тональности** новостей и макро-контекста.

**Pайплайн дообучения (`training/finbert_sft/`):**

| Этап | Скрипт | Описание |
|------|--------|----------|
| Dataset | `dataset.py` | Financial PhraseBank (3 класса: positive/neutral/negative) |
| Training | `train.py` | SFT с HuggingFace Trainer, early stopping, eval по F1 |
| Evaluation | `evaluate.py` | Classification report, confusion matrix |
| Export | `export_onnx.py` | Экспорт в ONNX с dynamic axes для batch/sequence |

**Инференс в Rust (`crates/mb-ml/src/`):**

- `session.rs` - ORT session pool с hot-reload (notify)
- `nlp.rs` - FinBERT tokenizer + inference + softmax

```rust
let nlp = FinBertInference::new("models/finbert")?;
let result = nlp.predict("компания показала рост выручки на 30%")?;
// NlpResult { label: "positive", confidence: 0.97, scores: [...] }
```

**Запуск дообучения:**
```bash
pip install -r training/requirements.txt
python training/finbert_sft/train.py    # Fine-tune FinBERT
python training/finbert_sft/evaluate.py # Оценка
python training/finbert_sft/export_onnx.py  # → models/finbert/model.onnx
```

### Анализ новостей

- Источники RSS: Interfax, Vedomosti, TASS, Prime, RBC
- LLM-анализ тональности (Ollama) или FinBERT ONNX
- Выделение ключевых событий

## 📚 Примеры использования

### Пример 1: Запуск Grid бота для SBER

1. Создайте конфиг:

```json
{
  "account_id": "grid_sber",
  "strategy": {
    "strategy": "grid",
    "parameters": {
      "grid_config": {
        "lower_price": 250.0,
        "upper_price": 300.0,
        "grid_levels": 11,
        "order_size": 10
      }
    }
  },
  "instruments": [{
    "figi": "BBG004730N88",
    "ticker": "SBER",
    "enabled": true
  }]
}
```

2. Запустите бота:
```bash
cargo run -p trader-bot
```

### Пример 2: AI-анализ с LLM

```bash
# Запуск с LLM-анализом новостей
RUST_LOG=info cargo run -p trader-bot

# Логи:
# [INFO] LLM-анализ: Positive (score: 0.65, confidence: 0.82)
# [INFO] Резюме: Позитивный новостной фон...
```

### Пример 3: Параллельная работа стратегий

```json
{
  "accounts": [
    {
      "account_id": "main",
      "strategy": { "strategy": "interval" },
      "instruments": [{"ticker": "TTECH", "enabled": true}]
    },
    {
      "account_id": "grid",
      "strategy": { "strategy": "grid" },
      "instruments": [{"ticker": "SBER", "enabled": true}]
    }
  ]
}
```

## 🔧 Troubleshooting

### Ошибка: "Инструмент не найден"

```
Error: Инструмент не найден: TTECH
```

**Решение:**
- Проверьте FIGI в конфигурации
- Убедитесь, что инструмент доступен для торговли

### Ошибка: "Недостаточно средств"

```
Error: Недостаточно средств для ордера
```

**Решение:**
- Увеличьте `min_balance_reserve`
- Уменьшите `order_size`
- Проверьте баланс в личном кабинете

### Ошибка подключения к Ollama

```
Error: Connection refused (os error 111)
```

**Решение:**
```bash
# Проверьте, запущен ли Ollama
docker ps | grep ollama

# Запустите Ollama
docker compose up -d ollama
```

### Бот не размещает ордера

**Возможные причины:**
1. Низкая уверенность сигнала (< 0.6)
2. Превышен лимит позиций
3. Недостаточный баланс

**Решение:**
- Проверьте логи на уровень confidence
- Увеличьте `max_open_positions`
- Проверьте доступный баланс

## 📊 Мониторинг и логи

### Уровни логирования

```bash
# Только ошибки
RUST_LOG=error cargo run -p trader-bot

# Информация (рекомендуется)
RUST_LOG=info cargo run -p trader-bot

# Подробные логи
RUST_LOG=debug cargo run -p trader-bot
```

### Ключевые события в логах

```
[INFO] Запуск Grid бота для SBER
[INFO] Grid сетка инициализирована, размещено ордеров: 10
[INFO] Ордер размещен: уровень=0, цена=250.00, сторона=Buy
[INFO] Сетка перебалансирована: отменено=2, размещено=3
[WARN] Риск: Высокая волатильность
[ERROR] Ошибка исполнения: Недостаточно средств
```

## 📝 Лицензия

MIT License - см. файл [LICENSE](./LICENSE)

## 🔗 Ссылки

- [Tinkoff Invest API](https://developer.tbank.ru/invest/intro/intro)
- [Документация Grid Bot](./GRID_BOT.md)
- [Ollama Documentation](https://ollama.ai)
- [Perplexica Documentation](./docs/ru/PERPLEXICA.md)
- [Perplexica GitHub](https://github.com/ItzCrazyKns/Perplexica)

## 🤝 Вклад в проект

1. Fork репозитория
2. Создайте feature branch
3. Внесите изменения
4. Отправьте PR

## 📧 Контакты

Вопросы и предложения: создайте issue в репозитории.