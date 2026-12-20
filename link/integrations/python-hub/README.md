# Коннектор bfmoe для Python-хаба BlackFox

`0001-bfmoe-connector.patch` — коммит `0a62685` ветки `feat/bfmoe-connector` репозитория хаба
(BlackFoxGroup AI), сделан от `0ff7318`. Здесь он лежит, чтобы сделанное было на GitHub:
у репозитория хаба нет своего удалённого репозитория для этой ветки.

Что меняет: `node_agent.py` (движок bfmoe), `inference_adapters.py` (BfmoeAdapter и
определение по `/health`), тесты `test_model_engines.py` и `test_inference_adapters.py`.

Применить в checkout хаба (не в боевом, а в отдельной ветке):

```powershell
git checkout -b feat/bfmoe-connector 0ff7318
git am path\to\0001-bfmoe-connector.patch
```

После слияния `node_agent.py` нужно подписать обычной процедурой хаба.
