# text-intent-model

P4 串口调度探针的主机侧训练、导出和整数参考实现（票 29）。已提交产物与权威
整数契约在 [`apps/arceos/p4-model-demo/model/`](../../apps/arceos/p4-model-demo/model/README.md)。

## 命令

```bash
# 训练（固定种子 20261205）、量化并导出模型与 golden 向量
python3 tools/text-intent-model/train.py

# 用纯整数参考实现分类单句
python3 tools/text-intent-model/reference.py "最晚迟了多久才醒？"
python3 tools/text-intent-model/reference.py "推理的时候高优先级任务插进来过吗？"
python3 tools/text-intent-model/reference.py "今天天气怎么样"

# 用已提交模型复查全部 golden 向量
python3 tools/text-intent-model/reference.py --check-golden

# 重新生成 P4 板端固定向量包（改动模型/golden 后必须执行）
python3 tools/text-intent-model/export_board.py

# 测试：整数管线一致性、资源上限、留出集指标、可复现导出
python3 -m unittest discover -s tools/text-intent-model/tests -t tools/text-intent-model -v
```

`train.py` 先把全部产物算在内存里，只有所有门禁都通过才写文件：载荷
≤ 16 KiB、工作缓冲上界 ≤ 4 KiB、留出集全对、固定边界句语义全对、留出/训练
最大字符二元组 Jaccard ≤ 0.5、正确已知句最小 margin 至少比 `unknown_margin`
高 2。任一失败就退出非零且不覆盖已有产物，失败句子打印在 stdout。若新载荷
SHA-256 与已提交的 `training_report.json` 不同，默认拒绝覆盖；确认要换基线时
才加 `--force`。

浮点训练在同一 Python/libm 上逐位可复现；`training_report.json` 记录 Python
版本与平台。换平台可能改变量化后的权重，此时 SHA 门禁会拦下重导出。

## 模型

字符 n-gram 哈希 + 多项逻辑回归，用确定性稀疏 SGD 训练（仅标准库，无外部
依赖）。导出时用一个全局比例把权重/偏置量化为 int8/int32，目标侧只做整数
推理。数据在 `data/train.jsonl`（124 条）与 `data/holdout.jsonl`（67 条），
全部为本票实现者手写的中文复述，不含外部语料；`other` 含“当前有哪些任务在
运行”这类提到调度但问其他指标的困难负例。权重来源是本目录 `train.py` 以种子
20261205 从零确定性训练，不使用任何外部预训练权重。

留出集在开发期用于选特征/轮数并补充覆盖训练复述，因此 67/67 是开发数字，不是
未触碰的验收分数；P4 的权威比对基准仍是固定的 golden 向量。留出集与训练集
已逐行去重，且 `max_holdout_overlap` 记录的最大字符二元组 Jaccard 为 0.500，
用来防止“只改一个字”的近似重复抬高分数。

## 文件

| 路径 | 作用 |
|---|---|
| `intent_model.py` | 归一化、哈希、训练、量化、整数推理、二进制编解码。 |
| `train.py` | 可复现导出入口。 |
| `reference.py` | 单句分类或 golden 复查 CLI。 |
| `export_board.py` | 生成 P4 板端 `BGV1` 固定向量包。 |
| `data/train.jsonl`、`data/holdout.jsonl` | 意图标注句子。 |
| `tests/test_model.py` | Unittest 门禁（15 项，含板端向量包一致性）。 |
