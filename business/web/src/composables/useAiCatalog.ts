/**
 * 平台 AI 模型库（识别场景 + 识别类别）。
 *
 * 路线编辑器配航点 / 航段「AI 识别」动作时用它。**数据源是平台模型库**，不是某只狗的
 * 板端：路线模板是园区 / 平台级资产，不该依赖某只狗在线，也不该拿某只狗的目录给学生
 * 校验（多狗各有各的模型包）。
 *
 * 链路：
 * - 每只狗的客户端 60s 读一次自己板端 `/api/detect/tasks`，随心跳 `aiCatalog` 上报；
 * - 业务平台把所有上报过的场景合并成平台模型库（`ai_scenes`，`GET /api/ai/scenes`）；
 * - 这里只读平台库，所以离线 / 某只狗不在场也能编辑；
 * - 某只狗缺某个模型包只是「部署可用性」：执行期服务端按**实际下发到的那只狗**上报的
 *   目录解析，缺了跳过该动作并写任务时间线（`missing_scene`，不会换别的模型跑）。
 *
 * 只按需加载（打开「添加航点动作」且类型选了 AI 识别），失败不抛异常，由调用方展示
 * `error` 并给「重新读取」。
 */
import { ref } from "vue";
import { aiApi, type AiSceneLibraryDevice } from "@/api/ops";
import type { BackpackCloudInfo, BackpackTask } from "@/api/backpack";

export interface LiveAiSelection {
  task: string;
  labels: string[];
  conf: number;
}

export function useAiCatalog() {
  const tasks = ref<BackpackTask[]>([]);
  const loading = ref(false);
  const error = ref("");
  /** 上报过模型目录的设备及各自可用场景（只读，用于可用性排查） */
  const devices = ref<AiSceneLibraryDevice[]>([]);
  /** 保留给选择器组件的 props（平台库没有「实时视频正在跑」与云端探针信息） */
  const live = ref<LiveAiSelection | null>(null);
  const cloud = ref<BackpackCloudInfo | null>(null);
  let seq = 0;

  async function load(force = false) {
    if (loading.value && !force) return;
    if (tasks.value.length && !force) return;
    const mine = ++seq;
    loading.value = true;
    error.value = "";
    try {
      const data = await aiApi.scenes();
      if (mine !== seq) return;
      // 归一化：板端场景 JSON 可能来自不同版本，补齐选择器要用的字段
      tasks.value = (data.scenes ?? []).map(item => ({
        ...item,
        name: item.name || item.task,
        desc: item.desc ?? "",
        nc: Number(item.nc) || (Array.isArray(item.labels) ? item.labels.length : 0),
        labels: Array.isArray(item.labels) ? item.labels : [],
        conf: typeof item.conf === "number" ? item.conf : 0.5,
        alarm: Array.isArray(item.alarm) ? item.alarm : [],
        target: item.target ?? "",
        model_size: Number(item.model_size) || 0,
        ok: item.ok !== false,
        issues: Array.isArray(item.issues) ? item.issues : []
      }));
      devices.value = data.devices ?? [];
      live.value = null;
      // 封面云端推理配置（默认模型 / 可选模型清单）：路线动作「云端模型」下拉用
      cloud.value = data.cloud ?? null;
      if (!tasks.value.length) {
        error.value =
          "平台 AI 模型库还是空的：还没有设备上报过板端模型目录（设备上线后会自动汇总）";
      }
    } catch (err) {
      if (mine !== seq) return;
      tasks.value = [];
      devices.value = [];
      live.value = null;
      cloud.value = null;
      error.value = err instanceof Error ? err.message : "读取平台 AI 模型库失败";
    } finally {
      if (mine === seq) loading.value = false;
    }
  }

  function taskOf(id: string) {
    return tasks.value.find(item => item.task === id) ?? null;
  }

  /** 某个场景的可用类别（与板端一致：过滤标记 `ignored` 的） */
  function labelsOf(id: string) {
    return (taskOf(id)?.labels ?? []).filter(label => !label.ignored);
  }

  return { tasks, loading, error, devices, live, cloud, load, taskOf, labelsOf };
}
