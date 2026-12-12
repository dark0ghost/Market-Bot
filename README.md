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
  "type": "trading",
  "credential": { "token": "..." },
  "accounts": [
    {
      "account_id": "main",
      "instruments": [
        {
          "figi": "TQBR",
          "ticker": "TTECH",
          "name": "Т-Технологии",
          "enabled": true,
          "max_position_pct": 0.15,
          "analysis_config": {
            "check_news": true,
            "technical_analysis": true,
            "fundamental_analysis": true
          }
        }
      ],
      "strategy": {
        "strategy": "interval",
        "parameters": {
          "interval_size": "1h",
          "days_back_to_consider": 30,
          "check_interval": 60
        }
      },
      "risk_management": {
        "max_loss_pct": 0.05,
        "take_profit_pct": 0.10,
        "stop_loss_pct": 0.03
      }
    }
  ],
  "mode": "sandbox",
  "llm_config": {
    "model": "fin-expert",
    "host": "http://localhost",
    "port": 11435
  }
}
```

### Параметры конфигурации

| Параметр | Тип | Описание |
|----------|-----|----------|
| `mode` | string | "sandbox" или "prod" |
| `strategy.strategy` | string | Тип стратегии |
| `risk_management.max_loss_pct` | f64 | Макс. потеря от баланса |
| `llm_config.model` | string | Модель для LLM-анализа |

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

Торговля на основе технического анализа и новостного фона.

```json
{
  "strategy": "interval",
  "parameters": {
    "interval_size": "1h",
    "days_back_to_consider": 30,
    "check_interval": 60
  }
}
```

### 3. Momentum

Торговля по тренду с использованием LLM для подтверждения.

### 4. Mean Reversion

Возврат к среднему с использованием Bollinger Bands.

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