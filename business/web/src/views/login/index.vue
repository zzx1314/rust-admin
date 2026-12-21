<script setup lang="ts">
import { onMounted, ref } from "vue";
import { useRoute, useRouter } from "vue-router";
import { ElMessage } from "element-plus";
import { SESSION_EXPIRED_KEY } from "@/api/http";
import { useAuthStore } from "@/stores/auth";
import { apiBaseUrl, isTauri, setStoredApiBase } from "@/utils/runtime";
import AppIcon from "@/components/AppIcon.vue";

const auth = useAuthStore();
const router = useRouter();
const route = useRoute();

const username = ref("");
const password = ref("");
const loading = ref(false);

// 桌面端（Tauri）默认连生产业务平台，需要时可在登录页改服务器地址；浏览器入口不渲染
const isDesktop = isTauri();
const serverOpen = ref(false);
const serverLabel = ref(apiBaseUrl());
const serverDraft = ref(apiBaseUrl());

function toggleServer() {
  serverOpen.value = !serverOpen.value;
  if (serverOpen.value) serverDraft.value = apiBaseUrl();
}

function applyServer() {
  const error = setStoredApiBase(serverDraft.value);
  if (error) {
    ElMessage.error(error);
    return;
  }
  serverLabel.value = apiBaseUrl();
  serverDraft.value = serverLabel.value;
  serverOpen.value = false;
  // 换服务器后旧登录态不再作数
  auth.logout();
  ElMessage.success(`服务器地址已保存：${serverLabel.value}`);
}

// 令牌过期被拦回来时（`http.ts` 硬跳转），在这里补一句原因；只提示一次
onMounted(() => {
  if (sessionStorage.getItem(SESSION_EXPIRED_KEY) !== "1") return;
  sessionStorage.removeItem(SESSION_EXPIRED_KEY);
  ElMessage.warning("登录已过期，请重新登录");
});

async function submit() {
  if (!username.value.trim() || !password.value) {
    ElMessage.warning("请输入用户名和密码");
    return;
  }
  loading.value = true;
  try {
    await auth.login(username.value.trim(), password.value);
    ElMessage.success("登录成功");
    const redirect =
      typeof route.query.redirect === "string" ? route.query.redirect : "/dashboard";
    router.push(redirect);
  } catch {
    /* handled by the http interceptor */
  } finally {
    loading.value = false;
  }
}
</script>

<template>
  <div class="login-page">
    <section class="login-visual">
      <div class="login-brand">
        <div class="brand-logo"><AppIcon name="dog" :size="26" /></div>
        <div>
          <b>机器狗巡检业务平台</b>
          <span>ROBODOG OPS</span>
        </div>
      </div>

      <div class="login-copy">
        <h1>让每一次巡检<br /><em>都可见、可控、可追溯</em></h1>
        <p>
          面向园区、设备与巡检任务的统一运营控制台。可视化编排航点与动作，
          实时掌握设备状态、任务进度与告警处置。
        </p>
        <div class="login-features">
          <div class="login-feature"><b>7</b>业务模块</div>
          <div class="login-feature"><b>24/7</b>设备监控</div>
          <div class="login-feature"><b>100%</b>过程留痕</div>
        </div>
      </div>

      <div class="login-feature" style="position: relative; z-index: 1">
        RoboDog OPS · 北京华郅技术
      </div>
    </section>

    <section class="login-form-wrap">
      <div class="login-card">
        <h2>登录控制台</h2>
        <p class="login-sub">
          使用中台账号登录；登录后只看到自己管辖的设备与自己名下机器狗采集的地图。
        </p>

        <div class="field">
          <label>用户名</label>
          <input v-model="username" class="input" placeholder="请输入用户名" @keydown.enter="submit" />
        </div>
        <div class="field">
          <label>密码</label>
          <input
            v-model="password"
            class="input"
            type="password"
            placeholder="请输入密码"
            @keydown.enter="submit"
          />
        </div>

        <button class="btn primary login-submit" :disabled="loading" @click="submit">
          <AppIcon name="shield" />
          {{ loading ? "正在登录…" : "进入控制台" }}
        </button>

        <div v-if="isDesktop" class="desktop-server">
          <div class="desktop-server-row">
            <button type="button" class="desktop-server-toggle" @click="toggleServer">
              <AppIcon name="settings" :size="13" />
              <span class="desktop-server-label">服务器：{{ serverLabel }}</span>
            </button>
            <span
              class="desktop-server-info"
              title="桌面端默认连接生产业务平台；需要连接内网或其他部署时点左侧修改，仅接受 https:// 地址"
            >
              <AppIcon name="info" :size="13" />
            </span>
          </div>
          <div v-if="serverOpen" class="desktop-server-edit">
            <input
              v-model="serverDraft"
              class="input"
              placeholder="https://39.107.55.13:3443/api"
              @keydown.enter="applyServer"
            />
            <button type="button" class="btn sm primary" @click="applyServer">应用</button>
          </div>
        </div>
      </div>
    </section>
  </div>
</template>
