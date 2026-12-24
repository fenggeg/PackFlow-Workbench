import {create} from 'zustand'
import {api} from '../services/tauri-api'
import {getErrorMessage} from '../utils/errors'
import {notifyError} from './useFeedbackStore'
import type {BuildEnvironment, EnvironmentSettings} from '../types/domain'

interface EnvironmentState {
  environment?: BuildEnvironment
  environmentSettings?: EnvironmentSettings
  savedProjectPaths: string[]
  /** 最近一次检测所属的项目根目录：刷新/保存环境时作为默认 projectRoot，避免丢失 Wrapper 与 JDK 需求 */
  activeProjectRoot: string
  loadSettings: () => Promise<void>
  detectForProject: (rootPath: string) => Promise<void>
  /** 返回是否刷新成功（失败时已内部提示） */
  refreshEnvironment: (projectRoot?: string) => Promise<boolean>
  /** 返回是否保存成功（失败时已内部提示） */
  updateEnvironment: (settings: EnvironmentSettings, projectRoot?: string) => Promise<boolean>
  getBoundProfileId: (projectPath: string) => string | undefined
  saveLastProjectPath: (rootPath: string) => Promise<void>
  removeSavedProject: (rootPath: string) => Promise<void>
}

/** 与后端 normalize_project_key 保持一致：统一分隔符方向、去掉结尾分隔符 */
export const normalizeProjectKey = (path: string) =>
  path.trim().replace(/\//g, '\\').replace(/\\+$/, '')

const normalizeProjectPaths = (paths: string[]) =>
  paths.reduce<string[]>((result, path) => {
    const trimmed = path.trim()
    if (!trimmed || result.some((item) => item.toLowerCase() === trimmed.toLowerCase())) {
      return result
    }
    return [...result, trimmed]
  }, [])

const upsertProjectPath = (paths: string[], rootPath: string) => {
  const trimmed = rootPath.trim()
  if (!trimmed) {
    return paths
  }
  return [
    trimmed,
    ...paths.filter((path) => path.toLowerCase() !== trimmed.toLowerCase()),
  ].slice(0, 20)
}

/**
 * 请求序号：项目切换或并发刷新时，只允许最新一次检测结果写入 store，
 * 避免旧请求迟到覆盖新项目的环境状态。
 */
let environmentRequestSeq = 0

export const useEnvironmentStore = create<EnvironmentState>((set, get) => ({
  savedProjectPaths: [],
  activeProjectRoot: '',

  loadSettings: async () => {
    try {
      const settings = await api.loadEnvironmentSettings()
      const savedProjectPaths = normalizeProjectPaths([
        ...(settings.projectPaths ?? []),
        ...(settings.lastProjectPath ? [settings.lastProjectPath] : []),
      ])
      set({
        savedProjectPaths,
        environmentSettings: settings,
      })
    } catch {
      // Browser preview or first launch — keep empty.
    }
  },

  detectForProject: async (rootPath: string) => {
    const requestId = ++environmentRequestSeq
    // 同步记录项目根目录：后续 refreshEnvironment/updateEnvironment 未显式传参时沿用
    set((state) => ({
      activeProjectRoot: rootPath,
      // 切换项目时先丢弃旧项目环境，避免检测完成前残留上一个项目的手动配置
      environment: state.activeProjectRoot === rootPath ? state.environment : undefined,
    }))
    try {
      const environment = await api.detectEnvironment(rootPath)
      if (requestId !== environmentRequestSeq) return
      set({environment})
    } catch {
      // Ignore detection errors.
    }
  },

  refreshEnvironment: async (projectRoot?: string) => {
    const root = projectRoot ?? get().activeProjectRoot
    const requestId = ++environmentRequestSeq
    set({activeProjectRoot: root})
    try {
      // 用户主动刷新：强制丢弃后端探测缓存，确保拿到最新环境
      const [environment, environmentSettings] = await Promise.all([
        api.detectEnvironment(root, true),
        api.loadEnvironmentSettings(),
      ])
      if (requestId !== environmentRequestSeq) return false
      set({environment, environmentSettings})
      return true
    } catch (error) {
      if (requestId === environmentRequestSeq) {
        notifyError('刷新环境失败', getErrorMessage(error))
      }
      return false
    }
  },

  updateEnvironment: async (settings: EnvironmentSettings, projectRoot?: string) => {
    const root = projectRoot ?? get().activeProjectRoot
    const requestId = ++environmentRequestSeq
    set({activeProjectRoot: root})
    try {
      await api.saveEnvironmentSettings({
        ...settings,
        profiles: settings.profiles ?? [],
        projectPaths: get().savedProjectPaths,
      })
      // 保存期间切换了项目：不要把旧项目的检测结果写到新项目上
      if (root !== get().activeProjectRoot) return false
      const environmentSettings = await api.loadEnvironmentSettings()
      const environment = await api.detectEnvironment(root)
      if (requestId !== environmentRequestSeq) return false
      set({environment, environmentSettings})
      return true
    } catch (error) {
      if (requestId === environmentRequestSeq) {
        notifyError('保存环境配置失败', getErrorMessage(error))
      }
      return false
    }
  },

  getBoundProfileId: (projectPath: string) => {
    const bindings = get().environmentSettings?.projectProfileBindings ?? {}
    // 后端保存的 key 已规范化，这里用同样的规则匹配，避免尾斜杠/斜杠方向/大小写差异查不到
    const key = normalizeProjectKey(projectPath)
    const matched = Object.keys(bindings).find(
      (item) => normalizeProjectKey(item).toLowerCase() === key.toLowerCase(),
    )
    return matched ? bindings[matched] : undefined
  },

  saveLastProjectPath: async (rootPath: string) => {
    set((state) => ({
      savedProjectPaths: upsertProjectPath(state.savedProjectPaths, rootPath),
    }))
    await api.saveLastProjectPath(rootPath)
  },

  removeSavedProject: async (rootPath: string) => {
    try {
      const settings = await api.removeSavedProjectPath(rootPath)
      set({
        savedProjectPaths: normalizeProjectPaths(settings.projectPaths ?? []),
      })
    } catch (error) {
      notifyError('移除项目路径失败', getErrorMessage(error))
    }
  },
}))
