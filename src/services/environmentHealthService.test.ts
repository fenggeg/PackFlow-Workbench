import {describe, expect, it} from 'vitest'
import {
  buildEnvironmentHealth,
  parseInstalledJavaMajor,
} from './environmentHealthService'
import type {BuildEnvironment} from '../types/domain'

const baseEnvironment = (overrides: Partial<BuildEnvironment> = {}): BuildEnvironment => ({
  javaHome: 'C:/jdk/17',
  javaPath: 'C:/jdk/17/bin/java.exe',
  javaVersion: 'openjdk version "17.0.1"',
  javaSource: 'auto',
  mavenHome: 'C:/maven',
  mavenPath: 'C:/maven/bin/mvn.cmd',
  mavenSource: 'auto',
  settingsXmlSource: 'auto',
  localRepoSource: 'auto',
  hasMavenWrapper: false,
  useMavenWrapper: false,
  wrapperSource: 'missing',
  gitSource: 'auto',
  status: 'ok',
  errors: [],
  ...overrides,
})

describe('environmentHealthService', () => {
  it('解析 Java 主版本号', () => {
    expect(parseInstalledJavaMajor('openjdk version "17.0.1" 2021-10-19')).toBe(17)
    expect(parseInstalledJavaMajor('java version "1.8.0_392"')).toBe(8)
    expect(parseInstalledJavaMajor(undefined)).toBeUndefined()
  })

  it('环境正常时没有问题', () => {
    expect(buildEnvironmentHealth(baseEnvironment())).toHaveLength(0)
  })

  it('缺少 JDK 与 Maven 时给出错误与下载引导', () => {
    const issues = buildEnvironmentHealth(
      baseEnvironment({javaHome: undefined, javaPath: undefined, mavenHome: undefined, mavenPath: undefined}),
    )
    expect(issues.map((issue) => issue.id)).toEqual(['jdk-missing', 'maven-missing'])
    expect(issues[0]?.actions.some((action) => action.kind === 'url')).toBe(true)
  })

  it('JDK 版本不匹配时给出警告', () => {
    const issues = buildEnvironmentHealth(
      baseEnvironment({
        javaVersion: 'openjdk version "11.0.2"',
        projectJdkRequirement: {
          versionSpec: '17',
          source: 'mavenCompilerRelease',
          resolvedMajor: 17,
        },
      }),
    )
    expect(issues.map((issue) => issue.id)).toContain('jdk-mismatch')
  })

  it('启用 Wrapper 但缺少 mvnw.cmd 时提示复制命令', () => {
    const issues = buildEnvironmentHealth(
      baseEnvironment({useMavenWrapper: true, hasMavenWrapper: false}),
    )
    expect(issues[0]?.id).toBe('wrapper-missing')
    expect(issues[0]?.actions.some((action) => action.kind === 'copy')).toBe(true)
  })

  it('项目有 Wrapper 且没有本机 Maven 时建议切换 Wrapper', () => {
    const issues = buildEnvironmentHealth(
      baseEnvironment({
        mavenHome: undefined,
        mavenPath: undefined,
        hasMavenWrapper: true,
        useMavenWrapper: false,
      }),
    )
    expect(issues[0]?.id).toBe('maven-uses-wrapper')
    expect(issues[0]?.actions.some((action) => action.kind === 'use-wrapper')).toBe(true)
  })

  it('已启用且存在 Wrapper 时不需要本机 Maven', () => {
    const issues = buildEnvironmentHealth(
      baseEnvironment({
        mavenHome: undefined,
        mavenPath: undefined,
        hasMavenWrapper: true,
        useMavenWrapper: true,
      }),
    )
    expect(issues).toHaveLength(0)
  })
})
