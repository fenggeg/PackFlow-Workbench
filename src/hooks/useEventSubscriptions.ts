import {useEffect} from 'react'
import {listen} from '@tauri-apps/api/event'
import {isTauriRuntime, registerBuildEvents} from '../services/tauri-api'
import {useBuildProgressStore} from '../store/useBuildProgressStore'
import {useBuildSessionStore} from '../store/useBuildSessionStore'
import {useAppStore} from '../store/useAppStore'

export function useEventSubscriptions() {
  const appendBuildLog = useAppStore((state) => state.appendBuildLog)
  const finishBuild = useAppStore((state) => state.finishBuild)
  const initialize = useAppStore((state) => state.initialize)
  const buildStatus = useBuildSessionStore((state) => state.status)
  const progressSnapshot = useBuildProgressStore((state) => state.snapshot)

  useEffect(() => {
    void initialize()

    let cleanupBuild: (() => void) | undefined
    let disposed = false

    void registerBuildEvents(
      (event) => {
        appendBuildLog(event)
      },
      (event) => {
        finishBuild(event)
      },
    ).then((unlisten) => {
      if (disposed) {
        unlisten()
        return
      }
      cleanupBuild = unlisten
    }).catch(() => {
      // 浏览器预览或非 Tauri 环境下监听可能失败，忽略即可
    })

    return () => {
      disposed = true
      cleanupBuild?.()
    }
  }, [
    appendBuildLog,
    finishBuild,
    initialize,
  ])

  // 系统托盘菜单：停止当前构建（走正常取消流程，保留状态机一致性）
  useEffect(() => {
    if (!isTauriRuntime()) return
    let unlisten: (() => void) | undefined
    let disposed = false
    void listen('tray-stop-build', () => {
      void useAppStore.getState().cancelBuild()
    })
      .then((cleanup) => {
        if (disposed) cleanup()
        else unlisten = cleanup
      })
      .catch(() => {
        // 忽略监听失败
      })
    return () => {
      disposed = true
      unlisten?.()
    }
  }, [])

  // Windows 任务栏构建进度：运行中显示百分比/不确定进度，结束或空闲时清除
  useEffect(() => {
    if (!isTauriRuntime()) return
    let cancelled = false
    const apply = async () => {
      try {
        // 动态导入，避免与标题栏按钮的按需加载冲突导致 chunk 重复打包
        const {getCurrentWindow, ProgressBarStatus} = await import('@tauri-apps/api/window')
        if (cancelled) return
        const windowHandle = getCurrentWindow()
        if (buildStatus === 'RUNNING') {
          if (progressSnapshot.indeterminate || !progressSnapshot.startedAt) {
            await windowHandle.setProgressBar({status: ProgressBarStatus.Indeterminate})
          } else {
            await windowHandle.setProgressBar({
              status: ProgressBarStatus.Normal,
              progress: Math.max(0, Math.min(100, progressSnapshot.percent)),
            })
          }
        } else {
          await windowHandle.setProgressBar({status: ProgressBarStatus.None})
        }
      } catch {
        // 不支持任务栏进度的环境忽略即可
      }
    }
    void apply()
    return () => {
      cancelled = true
    }
  }, [
    buildStatus,
    progressSnapshot.indeterminate,
    progressSnapshot.startedAt,
    progressSnapshot.percent,
  ])
}
