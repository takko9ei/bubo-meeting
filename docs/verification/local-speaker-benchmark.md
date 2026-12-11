# 本地自动发言人分离验收

基线是合并 PR #15 后的 `083d2286f2ab33e92176b9f0e54dc83342e29bc6`。基准只调用共享的 sherpa-onnx 分离入口 `pipeline_core diarize`。只有单声道音频进入分离器，默认自动组没有人工标记和预计人数。流程正确性和分离准确性分别验收。

## 预设对照与判断条件

- 合成数据包含 5 段校准录音和 5 段留出录音。两组各有两个单人对照、两个双人录音和一个三人录音。合成录音使用不同台词、轮次、时长及音量，覆盖相近声线、长静音和重叠。两组可能复用 Flite 声线，独立性以录音和台词为单位。
- 基线阈值为 0.90。仅在校准集试探 0.75 和 0.60 两个阈值，参数与运行入口之外的模型和输入一致。候选须多正确估计至少一个多人录音的人数，校准微平均 DER 至少减少 5 个百分点，两条单人对照均保留一组且任何单人 DER 上升不超过 3 个百分点。
- 从达到门槛的校准候选中选择 DER 较低者。只验证该阈值在合成留出集能否满足同样门槛，同时要求公开留出集微平均 DER 增幅不超过 5 个百分点。校准没有合格项时，保留原阈值，留出集只运行原设置。原 PR #16 对照不参与调参。

校准结果选出 0.60，人数命中从 2/5 提升至 4/5，微平均 DER 从 28.7% 降至 13.4%，两条单人对照保持原结果。0.75 与 0.90 的分离结果相同。随后才运行留出集。

## 如何复核

需要 Python 3.11+、含 `flite` 滤镜的 FFmpeg 和现有 Bubo 本地分离模型。工具在运行分离前逐个核对 ONNX 的仓库固定 SHA256，缺失或不匹配时直接报错。现有模型缓存可以直接复用。已有的 sherpa-onnx 构建说明见 [本地管线工具](../../tools/pipeline)。

```sh
cargo build --locked -p bubo-core --features speech --example pipeline_core
python3 -B tools/verify/speaker-benchmark/bench.py generate /tmp/bubo-speaker-synth
python3 -B tools/verify/speaker-benchmark/bench.py score \
  --engine target/debug/examples/pipeline_core --models /path/to/local/models \
  --manifest /tmp/bubo-speaker-synth/manifest.json --split calibration \
  --output /tmp/bubo-speaker-calibration.json
python3 -B -m unittest discover -s tools/verify/speaker-benchmark
```

另以 `--split holdout` 重跑合成留出集。基线和探针分别在相同基线文件上把 `speech.rs` 的 `FastClusteringConfig.threshold` 设为 0.90、0.75、0.60 后构建。分离、聚类模型文件和其他参数保持一致。评估的所有版本都以自动人数调用。

公开留出集使用 **AMI Meeting Corpus（AMI Consortium，CC BY 4.0）** 的 ES2002a、ES2016a。各取 Array1-01 单路远场麦克风的 `[120,155)` 秒，未混入其他麦克风。窗口按人工时间标注选出，选择时间早于查看分离结果。音频与人工 v1.6.2 标注的出处和许可均由发布方确认。派生片段只裁剪时间，标注同步裁切并重置时间原点。仓库随附脚本、来源及校验值。音频与转录原文均不入库。[AMI 语料库](https://groups.inf.ed.ac.uk/ami/corpus/)、[官方信号和标注下载说明](https://groups.inf.ed.ac.uk/ami/download/)、[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)

从官方镜像把 [ES2002a Array1-01](https://groups.inf.ed.ac.uk/ami/AMICorpusMirror/amicorpus/ES2002a/audio/ES2002a.Array1-01.wav)、[ES2016a Array1-01](https://groups.inf.ed.ac.uk/ami/AMICorpusMirror/amicorpus/ES2016a/audio/ES2016a.Array1-01.wav) 及 [人工标注 v1.6.2](https://groups.inf.ed.ac.uk/ami/AMICorpusAnnotations/ami_public_manual_1.6.2.zip) 放在同一个本地目录后运行。脚本不联网，逐文件核对源文件 SHA256。公开与合成数据可以一起运行，结果分别聚合。

```sh
python3 -B tools/verify/speaker-benchmark/prepare_ami.py /path/to/ami /tmp/bubo-speaker-ami
python3 -B tools/verify/speaker-benchmark/bench.py score \
  --engine target/debug/examples/pipeline_core --models /path/to/local/models \
  --manifest /tmp/bubo-speaker-synth/manifest.json \
  --manifest /tmp/bubo-speaker-ami/manifest.json \
  --split holdout --split public_holdout --output /tmp/bubo-speaker-holdout.json
```

人数按整个片段中出现的参考声线或匿名组计数。DER 在整段时间上做全局一对一标签配对，分开报告漏检、误报和说话人混淆的时间，计入重叠与静音，无边界宽限。合成参考使用 PCM 放置位置，语音首尾按 10 ms 能量窗修剪，内部停顿仍算作该次发言。AMI 使用人工 `transcriber_start/end`，与基准常见的评分口径可能不同。RTF 是每段单独运行的进程墙钟时间除以音频时长，包含启动、模型校验与加载。

## 实测结果

在 Linux x86_64（AMD EPYC 9V74，sherpa-onnx 2.0.3，分离器配置两线程）用实际 ONNX 模型逐条运行。原 PR #16 的合成双人 WAV 用 0.90 重跑后，四段发言仍全部归为同一组。用 0.60 对同一 WAV 重跑后，四段按 A/B/A/B 分组。该录音的 SHA256 和两次原始分组列在 [逐段测量记录](local-speaker-benchmark-results.json)。

| 数据 | 人数恰好命中 | 人数平均绝对误差 | 微平均 DER | RTF |
| --- | ---: | ---: | ---: | ---: |
| 合成校准 5 段 | 2/5 → 4/5 | 0.6 → 0.2 | 28.7% → 13.4% | 0.210 → 0.198 |
| 合成留出 5 段 | 2/5 → 4/5 | 0.8 → 0.2 | 31.8% → 8.1% | 0.204 → 0.204 |
| AMI 单麦留出 2 段 | 0/2 → 0/2 | 2.0 → 1.0 | 22.8% → 12.6% | 0.218 → 0.224 |

四段合成单人对照的组数与全部计分项均保持原结果。合成留出集中，两段双人录音全部从一组改善为两组，三人录音仍少估一人。公开 ES2002a 录音中，四人由一组变成三组，DER 从 37.5% 降为 18.6%。公开 ES2016a 录音中，三人仍被分成两组，DER 保持 5.5%。校准集中，相近声线加重叠仍有一段双人被合成一组。最终同一份应用分离代码构建的 CLI 在留出集重跑，人数和全部计分项与 0.60 探针结果一致。

## 产品行为与边界

- 仅默认自动人数使用 0.60。填写预计人数时继续使用原配置；录音时的人工标记、转录稿中的人工归属与会议纪要校验仍走原路径。自动结果只有一个聚类时，界面提示核对多人的归属，并在没有已保存映射时提示可填写预计人数。一个组是引擎的结果，不能据此推定现场人数。
- 现有会议正常打开。主动重处理时，0.60 自动分离仅复用新版自动缓存。旧的显式人数缓存和 ASR 缓存可继续使用。此处以 #17 为基础，确保分离缓存更新仍走保存转录和人工修正的独立阶段路径。
- 分离准确率与故障隔离分别验收。已在最终 PR 的 #17 流程中注入分离故障，确认重开后仍有音频和 ASR，重试复用了转录并保留人工选择。替换转录时会丢弃在途旧结果。纪要合成测试检查人工 / 自动 / 未知归属的区分，并校验错误的发言人与时间引用。测试使用合成数据和假 Codex，无法评估模型的语义判断。
- 当前样本不足以验收无提示多人分离；两段公开录音均低估人数，也未覆盖多语种、更多真实声线、不同麦克风距离和复杂重叠。下一轮应固定参数，用更多未参与调参的公开单人及多人录音检验误拆和漏拆，再在 Apple Silicon Finder 安装版复跑。Linux RTF 仅用于这批同机对照。
