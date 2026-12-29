<script setup lang="ts">
import { useRenderIcon } from "@/components/ReIcon/src/hooks";
import More from "~icons/ep/more-filled";
import { PureTableBar } from "@/components/RePureTableBar";
import PureTable from "@pureadmin/table";
import DogSearchForm from "@/components/DogUI/DogSearchForm.vue";
import DogTableActions from "@/components/DogUI/DogTableActions.vue";
import { DEVICE_COMMANDS, DEVICE_STATUS, useDogDevice } from "./hook";
import ShellTerminal from "./ShellTerminal.vue";

defineOptions({ name: "DogDevice" });

const {
  rules,
  columns,
  queryForm,
  queryFields,
  moreQueryFields,
  dataList,
  loading,
  pagination,
  selection,
  selectedIds,
  users,
  syncingId,
  sendingId,
  dispatchingId,
  dialogFormVisible,
  title,
  addForm,
  assignVisible,
  assignUsers,
  assignMode,
  assignIds,
  dispatchVisible,
  dispatchDevice,
  dispatchForm,
  runtimeVisible,
  runtimeLoading,
  runtimeDevice,
  runtimeData,
  shellVisible,
  shellDevice,
  shellInitialExec,
  releaseVisible,
  releaseLoading,
  releaseDevice,
  releasePackages,
  releaseDispatching,
  releaseTargetLabel,
  formatBytes,
  loadReleases,
  runRelease,
  mediaSyncVisible,
  mediaSyncLoading,
  mediaSyncDevice,
  mediaSyncAction,
  mediaSyncStatus,
  mediaSyncPolling,
  mediaSyncEmptyHint,
  onSearch,
  handleSizeChange,
  handleCurrentChange,
  handleSelectionChange,
  handleUpdate,
  handleSubmit,
  handleDelete,
  openAssign,
  submitAssign,
  submitUnassign,
  handleRowCommand,
  submitDispatch,
  openMediaSync,
  fetchMediaSyncStatus,
  stopMediaSyncPolling,
  cancel
} = useDogDevice();
</script>

<template>
  <div class="main">
    <DogSearchForm
      v-model="queryForm"
      :fields="queryFields"
      :more-fields="moreQueryFields"
      :loading="loading"
      @search="onSearch"
      @reset="cancel"
    />
    <PureTableBar title="设备列表" :columns="columns" @refresh="onSearch">
      <template #buttons>
        <!-- 设备台账由业务平台同步，中台不再手工新增 -->
        <el-button
          type="success"
          plain
          :disabled="!selectedIds.length"
          @click="openAssign(selection)"
        >
          批量分配用户
        </el-button>
      </template>
      <template v-slot="{ size, checkList, dynamicColumns }">
        <pure-table
          border
          adaptive
          align-whole="center"
          showOverflowTooltip
          table-layout="auto"
          :loading="loading"
          :size="size"
          :data="dataList"
          :columns="dynamicColumns"
          :checkList="checkList"
          :pagination="pagination"
          :paginationSmall="size === 'small'"
          :header-cell-style="{
            background: 'var(--el-table-row-hover-bg-color)',
            color: 'var(--el-text-color-primary)'
          }"
          @selection-change="handleSelectionChange"
          @page-size-change="handleSizeChange"
          @page-current-change="handleCurrentChange"
        >
          <!-- 操作列：只留「修改 / 删除」+ 一个「更多」菜单（与用户管理一致） -->
          <!-- 「更多」按语义分组：用户与任务 / 同步指令 / 同步状态 / 设备运维 -->
          <template #operation="{ row }">
            <DogTableActions
              :row="row"
              :size="size"
              @edit="handleUpdate(row)"
              @delete="handleDelete(row)"
            >
              <template #extra="{ row: current, size: currentSize }">
                <el-dropdown
                  trigger="click"
                  @command="
                    (command: string) => handleRowCommand(current, command)
                  "
                >
                  <el-button
                    class="reset-margin"
                    link
                    type="primary"
                    :size="currentSize"
                    :icon="useRenderIcon(More)"
                    :loading="
                      sendingId === current.id || syncingId === current.id
                    "
                  />
                  <template #dropdown>
                    <el-dropdown-menu>
                      <el-dropdown-item disabled class="menu-group">
                        用户与任务
                      </el-dropdown-item>
                      <el-dropdown-item command="assign"
                        >分配用户</el-dropdown-item
                      >
                      <el-dropdown-item command="dispatch"
                        >下发任务</el-dropdown-item
                      >
                      <el-dropdown-item divided disabled class="menu-group">
                        同步指令
                      </el-dropdown-item>
                      <el-dropdown-item command="sync"
                        >同步地图</el-dropdown-item
                      >
                      <el-dropdown-item
                        v-for="command in DEVICE_COMMANDS"
                        :key="command"
                        :command="`cmd:${command}`"
                        :disabled="sendingId === current.id"
                      >
                        {{ command }}
                      </el-dropdown-item>
                      <el-dropdown-item divided disabled class="menu-group">
                        同步状态
                      </el-dropdown-item>
                      <el-dropdown-item command="mapSync"
                        >地图同步状态</el-dropdown-item
                      >
                      <el-dropdown-item command="media"
                        >媒体同步状态</el-dropdown-item
                      >
                      <el-dropdown-item command="records"
                        >录像回传状态</el-dropdown-item
                      >
                      <el-dropdown-item divided disabled class="menu-group">
                        设备运维
                      </el-dropdown-item>
                      <el-dropdown-item command="runtime"
                        >运行态</el-dropdown-item
                      >
                      <el-dropdown-item command="shell"
                        >远程终端</el-dropdown-item
                      >
                      <el-dropdown-item command="release"
                        >发布包</el-dropdown-item
                      >
                    </el-dropdown-menu>
                  </template>
                </el-dropdown>
              </template>
            </DogTableActions>
          </template>
        </pure-table>
      </template>
    </PureTableBar>

    <el-dialog
      v-model="dialogFormVisible"
      :title="title"
      width="620px"
      @close="cancel"
    >
      <el-form :model="addForm" :rules="rules" label-width="100px">
        <el-form-item label="设备编号" prop="deviceId">
          <el-input
            v-model="addForm.deviceId"
            :disabled="addForm.id !== null"
            placeholder="与业务平台 deviceId 一致"
          />
        </el-form-item>
        <el-form-item label="设备名称" prop="deviceName">
          <el-input v-model="addForm.deviceName" />
        </el-form-item>
        <el-form-item label="型号" prop="model">
          <el-input v-model="addForm.model" />
        </el-form-item>
        <el-form-item label="设备状态" prop="status">
          <el-select v-model="addForm.status" style="width: 100%">
            <el-option
              v-for="status in DEVICE_STATUS"
              :key="status"
              :label="status"
              :value="status"
            />
          </el-select>
        </el-form-item>
        <el-form-item label="设备 IP" prop="deviceIp">
          <el-input v-model="addForm.deviceIp" />
        </el-form-item>
        <el-form-item label="固件版本" prop="firmware">
          <el-input v-model="addForm.firmware" />
        </el-form-item>
        <el-form-item label="园区编码" prop="parkCode">
          <el-input
            v-model="addForm.parkCode"
            placeholder="业务库 parks.park_code"
          />
        </el-form-item>
        <el-form-item label="园区名称" prop="parkName">
          <el-input v-model="addForm.parkName" />
        </el-form-item>
        <el-form-item label="备注" prop="remarks">
          <el-input v-model="addForm.remarks" type="textarea" :rows="3" />
        </el-form-item>
      </el-form>
      <template #footer>
        <el-button @click="cancel">取消</el-button>
        <el-button type="primary" @click="handleSubmit">确认</el-button>
      </template>
    </el-dialog>

    <el-dialog v-model="assignVisible" title="分配设备用户" width="560px">
      <div class="assign-summary">
        已选择 <b>{{ assignIds.length }}</b> 台设备
      </div>
      <el-form label-width="90px">
        <el-form-item label="分配方式">
          <el-radio-group v-model="assignMode">
            <el-radio value="append">追加（保留已有分配）</el-radio>
            <el-radio value="replace">覆盖（清空后重新分配）</el-radio>
          </el-radio-group>
        </el-form-item>
        <el-form-item label="选择用户">
          <el-select
            v-model="assignUsers"
            multiple
            filterable
            style="width: 100%"
            placeholder="选择中台账号"
          >
            <el-option
              v-for="user in users"
              :key="user.id"
              :label="`${user.realName || user.username}（${user.username}）`"
              :value="user.id"
            />
          </el-select>
        </el-form-item>
      </el-form>
      <template #footer>
        <el-button @click="assignVisible = false">取消</el-button>
        <el-button type="danger" plain @click="submitUnassign">
          解除分配
        </el-button>
        <el-button type="primary" @click="submitAssign">确认分配</el-button>
      </template>
    </el-dialog>

    <el-dialog v-model="dispatchVisible" title="下发巡检任务" width="560px">
      <el-alert
        type="info"
        :closable="false"
        show-icon
        title="路线（含航点 / 航段 / 动作）由业务平台巡检路线维护，这里填写其路线 ID"
      />
      <el-form label-width="100px" style="margin-top: 16px">
        <el-form-item label="设备">
          <span>
            {{ dispatchDevice?.deviceName || dispatchDevice?.deviceId }}
            <span class="text-muted">（{{ dispatchDevice?.deviceId }}）</span>
          </span>
        </el-form-item>
        <el-form-item label="任务名称" required>
          <el-input
            v-model="dispatchForm.taskName"
            placeholder="例如：A 区夜间巡检"
          />
        </el-form-item>
        <el-form-item label="路线 ID" required>
          <el-input-number
            v-model="dispatchForm.routeId"
            :min="1"
            :controls="false"
            style="width: 160px"
          />
        </el-form-item>
        <el-form-item label="计划开始">
          <el-date-picker
            v-model="dispatchForm.planStart"
            type="datetime"
            value-format="YYYY-MM-DD HH:mm:ss"
            placeholder="留空表示立即"
            style="width: 100%"
          />
        </el-form-item>
        <el-form-item label="计划结束">
          <el-date-picker
            v-model="dispatchForm.planEnd"
            type="datetime"
            value-format="YYYY-MM-DD HH:mm:ss"
            placeholder="可选"
            style="width: 100%"
          />
        </el-form-item>
        <el-form-item label="跑完去哪">
          <el-select
            v-model="dispatchForm.endTask"
            placeholder="跟随路线"
            style="width: 100%"
          >
            <el-option label="跟随路线（闭环自动返航）" value="" />
            <el-option label="原地待命（不返航）" value="none" />
            <el-option label="返回起点" value="return_to_start" />
            <el-option label="返回充电点" value="return_to_charge" />
          </el-select>
          <div class="text-hint">
            默认跟随路线：闭环路线跑完自动返回起点。选「原地待命」会停在最后一个航点。
          </div>
        </el-form-item>
        <el-form-item label="备注">
          <el-input
            v-model="dispatchForm.description"
            type="textarea"
            :rows="2"
          />
        </el-form-item>
      </el-form>
      <template #footer>
        <el-button @click="dispatchVisible = false">取消</el-button>
        <el-button
          type="primary"
          :loading="dispatchingId === dispatchDevice?.id"
          @click="submitDispatch"
        >
          下发任务
        </el-button>
      </template>
    </el-dialog>

    <el-drawer
      v-model="runtimeVisible"
      size="480px"
      :title="`设备运行态 · ${runtimeDevice?.deviceName || runtimeDevice?.deviceId || ''}`"
    >
      <div v-loading="runtimeLoading">
        <el-descriptions v-if="runtimeData" :column="1" border>
          <el-descriptions-item label="在线">
            <el-tag
              :type="runtimeData.online ? 'success' : 'info'"
              size="small"
            >
              {{ runtimeData.online ? "已连接" : "未连接" }}
            </el-tag>
          </el-descriptions-item>
          <el-descriptions-item label="设备状态">
            {{ runtimeData.status }}
          </el-descriptions-item>
          <el-descriptions-item label="本体链路">
            <el-tag
              :type="
                runtimeData.bodyOnline
                  ? 'success'
                  : runtimeData.runMode === 'sim'
                    ? 'info'
                    : 'warning'
              "
              size="small"
            >
              {{
                runtimeData.bodyOnline
                  ? "在线"
                  : runtimeData.runMode === "sim"
                    ? "模拟模式"
                    : "本体离线"
              }}
            </el-tag>
          </el-descriptions-item>
          <el-descriptions-item label="电量">
            {{ runtimeData.bodyOnline ? `${runtimeData.battery}%` : "—" }}
          </el-descriptions-item>
          <el-descriptions-item label="工作模式">
            {{ runtimeData.robotMode || "—" }}
          </el-descriptions-item>
          <el-descriptions-item label="充电状态">
            {{
              runtimeData.bodyOnline
                ? runtimeData.charging
                  ? "充电中"
                  : "未充电"
                : "—"
            }}
          </el-descriptions-item>
          <el-descriptions-item label="信号">
            {{ runtimeData.signal }}
          </el-descriptions-item>
          <el-descriptions-item label="园区">
            {{ runtimeData.parkName || "未绑定" }}
          </el-descriptions-item>
          <el-descriptions-item label="最近心跳">
            {{ runtimeData.lastHeartbeat || "-" }}
          </el-descriptions-item>
          <el-descriptions-item label="当前任务">
            {{ runtimeData.currentTaskName || "-" }}
          </el-descriptions-item>
          <el-descriptions-item label="任务进度">
            <template v-if="runtimeData.currentTask">
              {{ runtimeData.currentTask.taskName }} ·
              {{ runtimeData.currentTask.taskStatus }} ·
              {{ runtimeData.currentTask.progress }}%
            </template>
            <span v-else class="text-muted">无任务</span>
          </el-descriptions-item>
          <el-descriptions-item label="接管人">
            {{ runtimeData.teleopHolder || "-" }}
          </el-descriptions-item>
        </el-descriptions>
        <el-empty v-else-if="!runtimeLoading" description="暂无运行数据" />
      </div>
    </el-drawer>

    <!-- 远程终端：现场独立的 shell 代理（不经过设备客户端，客户端重启不影响） -->
    <el-drawer
      v-model="shellVisible"
      size="72%"
      :title="`远程终端 · ${shellDevice?.deviceName || shellDevice?.deviceId || ''}`"
      destroy-on-close
    >
      <ShellTerminal
        v-if="shellDevice"
        :device-id="shellDevice.id"
        :device-name="shellDevice.deviceName"
        :initial-exec="shellInitialExec"
      />
    </el-drawer>

    <!-- 发布包：中台托管安装包，设备用签名链接自己下载；终端通道只执行
         「下载 → sha256 校验 → 安装」，校验不过绝不安装 -->
    <el-dialog
      v-model="releaseVisible"
      width="760px"
      :title="`发布包 · ${releaseDevice?.deviceName || releaseDevice?.deviceId || ''}`"
    >
      <el-alert
        type="info"
        :closable="false"
        show-icon
        title="设备从中台下载安装包，通道只负责执行「下载 → 校验 → 安装」"
        description="下载走 15 分钟有效的签名链接（支持断点续传），sha256 校验不通过不会安装；升级目标按包名自动识别（client / shell-agent / backpack），认不出只能下载校验。下发后会在「远程终端」里显示实时输出。包放在中台的 releases 目录里（scp 上去即可）。"
      />
      <div v-loading="releaseLoading" class="release-body">
        <el-empty
          v-if="!releasePackages.length && !releaseLoading"
          description="还没有发布包（把安装包 scp 到中台 <upload_dir>/releases/ 即可）"
        />
        <el-table v-else :data="releasePackages" size="small" max-height="360">
          <el-table-column
            prop="name"
            label="包名"
            min-width="230"
            show-overflow-tooltip
          />
          <el-table-column label="大小" width="90">
            <template #default="{ row }">{{ formatBytes(row.size) }}</template>
          </el-table-column>
          <el-table-column prop="updatedAt" label="更新时间" width="160" />
          <el-table-column label="sha256" width="120">
            <template #default="{ row }">
              <code>{{ String(row.sha256 || "").slice(0, 12) }}…</code>
            </template>
          </el-table-column>
          <el-table-column label="升级目标" width="110">
            <template #default="{ row }">
              <el-tag
                v-if="row.upgradeAction"
                size="small"
                type="info"
                effect="plain"
              >
                {{ releaseTargetLabel(row.upgradeAction) }}
              </el-tag>
              <span v-else class="text-muted">未识别</span>
            </template>
          </el-table-column>
          <el-table-column label="操作" width="180" fixed="right">
            <template #default="{ row }">
              <el-button
                size="small"
                :loading="releaseDispatching === `${row.name}:download`"
                :disabled="!!releaseDispatching"
                @click="runRelease(row.name, 'download')"
              >
                下载
              </el-button>
              <el-button
                size="small"
                type="primary"
                :loading="releaseDispatching === `${row.name}:upgrade`"
                :disabled="!!releaseDispatching || !row.upgradeAction"
                @click="runRelease(row.name)"
              >
                升级
              </el-button>
            </template>
          </el-table-column>
        </el-table>
      </div>
      <template #footer>
        <el-button :loading="releaseLoading" @click="loadReleases"
          >刷新</el-button
        >
        <el-button @click="releaseVisible = false">关闭</el-button>
      </template>
    </el-dialog>

    <!-- 长任务（「同步媒体」/「回传录像」/「同步地图」）进度 / 结论：下发只回
         「已下发」，扫了多少、传了多少、哪张失败靠这里看 -->
    <el-dialog
      v-model="mediaSyncVisible"
      width="560px"
      :title="`${mediaSyncAction} · ${mediaSyncDevice?.deviceName || mediaSyncDevice?.deviceId || ''}`"
      @closed="stopMediaSyncPolling"
    >
      <div v-loading="mediaSyncLoading && !mediaSyncStatus">
        <el-alert
          v-if="!mediaSyncStatus"
          type="info"
          :closable="false"
          :title="`这台设备还没有「${mediaSyncAction}」记录`"
          :description="mediaSyncEmptyHint"
        />
        <template v-else>
          <el-descriptions :column="1" border>
            <el-descriptions-item label="状态">
              <el-tag
                :type="
                  mediaSyncStatus.status === 'succeeded'
                    ? 'success'
                    : mediaSyncStatus.status === 'failed'
                      ? 'danger'
                      : mediaSyncStatus.stale
                        ? 'warning'
                        : 'primary'
                "
                size="small"
              >
                {{
                  mediaSyncStatus.status === "succeeded"
                    ? "已完成"
                    : mediaSyncStatus.status === "failed"
                      ? "失败"
                      : mediaSyncStatus.stale
                        ? "无回报"
                        : "同步中"
                }}
              </el-tag>
              <span
                v-if="mediaSyncPolling"
                class="text-hint"
                style="margin-left: var(--dog-space-2)"
                >自动刷新中…</span
              >
            </el-descriptions-item>
            <el-descriptions-item label="说明">
              {{ mediaSyncStatus.message || "-" }}
            </el-descriptions-item>
            <el-descriptions-item label="下发时间">
              {{ mediaSyncStatus.createTime || "-" }}
            </el-descriptions-item>
            <el-descriptions-item label="最近更新">
              {{ mediaSyncStatus.updateTime || "-" }}
            </el-descriptions-item>
          </el-descriptions>
          <el-alert
            v-if="mediaSyncStatus.stale"
            style="margin-top: 12px"
            type="warning"
            :closable="false"
            title="设备超过 10 分钟没有回报"
            :description="`可能是客户端掉线或任务卡住：先看设备是否在线，必要时重新点一次「${mediaSyncAction}」。`"
          />
          <el-alert
            v-else-if="
              mediaSyncStatus.status === 'succeeded' &&
              mediaSyncStatus.result &&
              mediaSyncStatus.result.remaining > 0 &&
              mediaSyncAction !== '同步地图'
            "
            style="margin-top: 12px"
            type="info"
            :closable="false"
            :title="
              mediaSyncAction === '回传录像'
                ? `板端还有 ${mediaSyncStatus.result.remaining} 段未回传`
                : `板端还有 ${mediaSyncStatus.result.remaining} 张未回传`
            "
            :description="`再点一次「${mediaSyncAction}」把剩下的传完。`"
          />
          <!-- 同步地图：失败项要能直接看到原因（登录不上 / 已发布不可覆盖 / 本体没这张目录） -->
          <el-alert
            v-else-if="
              mediaSyncAction === '同步地图' &&
              mediaSyncStatus.status === 'failed' &&
              mediaSyncStatus.message
            "
            style="margin-top: 12px"
            type="error"
            :closable="false"
            title="同步失败"
            :description="mediaSyncStatus.message"
          />
        </template>
      </div>
      <template #footer>
        <el-button @click="fetchMediaSyncStatus">刷新</el-button>
        <el-button
          v-if="mediaSyncDevice"
          type="primary"
          plain
          @click="openMediaSync(mediaSyncDevice)"
          >继续轮询</el-button
        >
        <el-button @click="mediaSyncVisible = false">关闭</el-button>
      </template>
    </el-dialog>
  </div>
</template>

<style scoped lang="scss">
/* 发布包列表：弹窗里留出高度，空态时不至于塌成一条 */
.release-body {
  min-height: 120px;
  margin-top: 12px;
}

/* 次要文本：占位色 #a8abb2 只有 2.3:1，改用 --dog-text-muted（白底 5.33:1） */
.text-muted {
  color: var(--dog-text-muted);
}

/* 12px 提示：字号走令牌，颜色同 .text-muted */
.text-hint {
  font-size: var(--dog-font-xs);
  line-height: var(--dog-line-body);
  color: var(--dog-text-muted);
}

.assign-summary {
  margin-bottom: 12px;
  color: var(--el-text-color-regular);
}

/* 「更多」菜单里的分组标题（不可点击） */
.menu-group {
  font-size: var(--dog-font-xs);
  color: var(--dog-text-muted);
  cursor: default;
}
</style>
