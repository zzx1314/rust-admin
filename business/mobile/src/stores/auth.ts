import { defineStore } from "pinia";
import { computed, ref } from "vue";
import { authApi } from "@/api/ops";
import { currentToken, tokenStorage, userStorage } from "@/api/http";
import type { UserInfo } from "@/api/types";
import { apiBaseUrl } from "@/utils/runtime";

export const useAuthStore = defineStore("auth", () => {
  const token = ref<string | null>(currentToken());
  const user = ref<UserInfo | null>(userStorage.get() as UserInfo | null);
  const apiBase = ref(apiBaseUrl());

  const loggedIn = computed(() => Boolean(token.value));
  const displayName = computed(() => user.value?.displayName || user.value?.username || "未登录");

  function applySession(nextToken: string, nextUser: UserInfo) {
    token.value = nextToken;
    user.value = nextUser;
    tokenStorage.set(nextToken);
    userStorage.set(nextUser);
  }

  async function login(username: string, password: string) {
    const result = await authApi.login(username, password);
    applySession(result.token, result.user);
    apiBase.value = apiBaseUrl();
    return result;
  }

  /** 刷新用户信息（页面挂载 / 令牌续期前） */
  async function ensureProfile() {
    if (!token.value) return;
    try {
      const me = await authApi.me();
      user.value = me;
      userStorage.set(me);
    } catch {
      /* 401 由 http 拦截器统一登出 */
    }
  }

  /** 滑动续期：令牌快到期（< 6h）时换一枚新的 */
  async function renewIfNeeded() {
    if (!token.value) return;
    try {
      const result = await authApi.refresh();
      applySession(result.token, result.user);
    } catch {
      /* 静默失败：下次请求再看 */
    }
  }

  function logout() {
    token.value = null;
    user.value = null;
    tokenStorage.clear();
  }

  return {
    token,
    user,
    apiBase,
    loggedIn,
    displayName,
    login,
    ensureProfile,
    renewIfNeeded,
    logout
  };
});
