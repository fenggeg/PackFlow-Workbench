import type {BuildEnvironment} from '../types/domain'

export type EnvironmentHealthActionKind =
  | 'url'
  | 'copy'
  | 'refresh'
  | 'manage-jdk'
  | 'manage-maven'
  | 'use-wrapper'
  | 'use-local-maven'

export interface EnvironmentHealthAction {
  label: string
  kind: EnvironmentHealthActionKind
  payload?: string
}

export interface EnvironmentHealthIssue {
  id: string
  severity: 'error' | 'warning'
  title: string
  detail: string
  actions: EnvironmentHealthAction[]
}

const JDK_DOWNLOAD_URL = 'https://adoptium.net/temurin/releases/'
const MAVEN_DOWNLOAD_URL = 'https://maven.apache.org/download.cgi'

/** 从 `java -version` 输出中解析已安装的 Java 主版本号 */
export function parseInstalledJavaMajor(version?: string): number | undefined {
  if (!version) return undefined
  const quoted = version.match(/version\s+"?(\d+)(?:\.(\d+))?/i)
  if (quoted) {
    const first = Number(quoted[1])
    if (first === 1 && quoted[2]) return Number(quoted[2])
    return first
  }
  const openjdk = version.match(/openjdk\s+(\d+)/i)
  return openjdk ? Number(openjdk[1]) : undefined
}

/** 根据当前构建环境生成体检问题与可执行的修复引导 */
export function buildEnvironmentHealth(environment?: BuildEnvironment): EnvironmentHealthIssue[] {
  if (!environment) {
    return [
      {
        id: 'not-detected',
        severity: 'warning',
        title: '尚未完成环境检测',
        detail: '选择项目后会自动检测 JDK 与 Maven；也可以点击重新检测立即刷新。',
        actions: [{label: '重新检测', kind: 'refresh'}],
      },
    ]
  }

  const issues: EnvironmentHealthIssue[] = []
  const hasJdk = Boolean(environment.javaHome || environment.javaPath)
  if (!hasJdk) {
    issues.push({
      id: 'jdk-missing',
      severity: 'error',
      title: '未找到可用的 JDK',
      detail: '编译打包需要带 javac 的 JDK。可安装 Temurin，或在环境中心手动指定 JDK 目录。',
      actions: [
        {label: '下载 JDK（Adoptium）', kind: 'url', payload: JDK_DOWNLOAD_URL},
        {label: '管理 JDK', kind: 'manage-jdk'},
        {label: '重新检测', kind: 'refresh'},
      ],
    })
  } else {
    const required = environment.projectJdkRequirement?.resolvedMajor
    const installed = parseInstalledJavaMajor(environment.javaVersion)
    if (required && installed && required !== installed) {
      issues.push({
        id: 'jdk-mismatch',
        severity: 'warning',
        title: `JDK 版本与项目要求不一致（要求 Java ${required}，当前 Java ${installed}）`,
        detail: '版本不匹配可能导致编译失败或运行异常，建议切换到匹配的 JDK。',
        actions: [
          {label: '下载对应 JDK', kind: 'url', payload: JDK_DOWNLOAD_URL},
          {label: '管理 JDK', kind: 'manage-jdk'},
          {label: '重新检测', kind: 'refresh'},
        ],
      })
    }
  }

  const hasMaven = Boolean(environment.mavenPath || environment.mavenHome)
  const mavenReady = hasMaven || (environment.useMavenWrapper && environment.hasMavenWrapper)
  if (environment.useMavenWrapper && !environment.hasMavenWrapper) {
    issues.push({
      id: 'wrapper-missing',
      severity: 'error',
      title: '已启用 Maven Wrapper，但项目根目录缺少 mvnw.cmd',
      detail: '可以在项目根目录生成 Wrapper，或复制命令后在终端执行。',
      actions: [
        {label: '复制生成命令', kind: 'copy', payload: 'mvn wrapper:wrapper'},
        {label: '改用本机 Maven', kind: 'use-local-maven'},
        {label: '手动指定 Maven', kind: 'manage-maven'},
      ],
    })
  } else if (!mavenReady) {
    if (environment.hasMavenWrapper && !environment.useMavenWrapper) {
      issues.push({
        id: 'maven-uses-wrapper',
        severity: 'warning',
        title: '未找到本机 Maven，但项目包含 Maven Wrapper',
        detail: '可以直接切换到项目自带的 Maven Wrapper，无需安装本机 Maven。',
        actions: [
          {label: '使用 Maven Wrapper', kind: 'use-wrapper'},
          {label: '手动指定 Maven', kind: 'manage-maven'},
        ],
      })
    } else {
      issues.push({
        id: 'maven-missing',
        severity: 'error',
        title: '未找到可用的 Maven',
        detail: '请安装 Maven 并配置 PATH，或在环境中心手动指定 mvn.cmd 路径。',
        actions: [
          {label: '下载 Maven', kind: 'url', payload: MAVEN_DOWNLOAD_URL},
          {label: '手动指定 Maven', kind: 'manage-maven'},
          {label: '重新检测', kind: 'refresh'},
        ],
      })
    }
  }

  return issues
}
