import {beforeEach, describe, expect, it, vi} from 'vitest'
import {useEnvironmentStore} from './useEnvironmentStore'
import type {BuildEnvironment} from '@/types/domain'

const {detectMock, loadSettingsMock, saveSettingsMock} = vi.hoisted(() => ({
  detectMock: vi.fn(),
  loadSettingsMock: vi.fn(),
  saveSettingsMock: vi.fn(),
}))

vi.mock('@/services/tauri-api', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/services/tauri-api')>()
  return {
    ...actual,
    api: {
      ...actual.api,
      detectEnvironment: (rootPath: string, forceRefresh?: boolean) =>
        forceRefresh === undefined
          ? detectMock(rootPath)
          : detectMock(rootPath, forceRefresh),
      loadEnvironmentSettings: () => loadSettingsMock(),
      saveEnvironmentSettings: (settings: unknown) => saveSettingsMock(settings),
    },
  }
})

const environmentOf = (javaHome = 'C:/jdk/17'): BuildEnvironment =>
  ({
    javaHome,
    javaSource: 'auto',
    mavenSource: 'auto',
    settingsXmlSource: 'auto',
    localRepoSource: 'auto',
    wrapperSource: 'auto',
    gitSource: 'auto',
    status: 'ok',
    errors: [],
    hasMavenWrapper: false,
    useMavenWrapper: false,
  }) as BuildEnvironment

describe('useEnvironmentStore 项目上下文', () => {
  beforeEach(() => {
    detectMock.mockReset()
    loadSettingsMock.mockReset()
    saveSettingsMock.mockReset()
    detectMock.mockResolvedValue(environmentOf())
    loadSettingsMock.mockResolvedValue({profiles: []})
    saveSettingsMock.mockResolvedValue(undefined)
    useEnvironmentStore.setState({
      environment: undefined,
      environmentSettings: undefined,
      savedProjectPaths: [],
      activeProjectRoot: '',
    })
  })

  it('refreshEnvironment 未显式传入 projectRoot 时沿用当前项目根目录', async () => {
    await useEnvironmentStore.getState().detectForProject('D:/repo/scs')
    detectMock.mockClear()

    await useEnvironmentStore.getState().refreshEnvironment()

    expect(detectMock).toHaveBeenCalledWith('D:/repo/scs', true)
    expect(detectMock).not.toHaveBeenCalledWith('', true)
  })

  it('updateEnvironment 未显式传入 projectRoot 时沿用当前项目根目录', async () => {
    await useEnvironmentStore.getState().detectForProject('D:/repo/scs')
    detectMock.mockClear()

    await useEnvironmentStore
      .getState()
      .updateEnvironment({profiles: [], activeProfileId: 'p1'})

    expect(detectMock).toHaveBeenCalledWith('D:/repo/scs')
  })

  it('保存期间切换项目后，旧项目的检测结果不会覆盖新项目环境', async () => {
    await useEnvironmentStore.getState().detectForProject('D:/repo/scs')
    const newEnv = environmentOf('C:/jdk/21')
    detectMock.mockImplementation(async (rootPath: string) =>
      rootPath === 'D:/repo/new' ? newEnv : environmentOf('C:/jdk/17'),
    )

    let releaseSave!: () => void
    const saveDone = new Promise<void>((resolve) => {
      releaseSave = resolve
    })
    saveSettingsMock.mockImplementationOnce(() => saveDone)

    const update = useEnvironmentStore
      .getState()
      .updateEnvironment({profiles: [], activeProfileId: 'p1'}, 'D:/repo/scs')
    // 保存尚未完成时切换到新项目（parseProjectPath 会调用 detectForProject）
    await useEnvironmentStore.getState().detectForProject('D:/repo/new')
    releaseSave()
    await update

    expect(useEnvironmentStore.getState().activeProjectRoot).toBe('D:/repo/new')
    expect(useEnvironmentStore.getState().environment).toEqual(newEnv)
  })
})
