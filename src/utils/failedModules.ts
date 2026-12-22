import type {BuildLogEvent, MavenModule} from '../types/domain'

/**
 * 从构建日志中提取失败模块的 artifactId。
 *
 * 覆盖两类 Maven 输出：
 * 1. `Failed to execute goal ... on project <artifact>`
 * 2. Reactor Summary 中带 `FAILURE` 的模块行
 */
export function extractFailedModuleArtifacts(lines: readonly string[]): string[] {
  const found = new Set<string>()
  const add = (value: string | undefined) => {
    const trimmed = value?.trim()
    if (trimmed) found.add(trimmed)
  }

  for (const raw of lines) {
    const line = raw.trim()
    const executeMatch = line.match(/Failed to execute goal .*?\bon project ([^:\s]+)/i)
    if (executeMatch) add(executeMatch[1])
    const quoteMatch = line.match(/on project ['"]([^'"]+)['"]/i)
    if (quoteMatch) add(quoteMatch[1])
  }

  let inSummary = false
  for (const raw of lines) {
    const line = raw.trim()
    if (/Reactor Summary/i.test(line)) {
      inSummary = true
      continue
    }
    if (!inSummary) continue
    if (/BUILD (SUCCESS|FAILURE)/i.test(line)) {
      inSummary = false
      continue
    }
    if (!/FAILURE/i.test(line)) continue
    const match = line.match(/^\[(?:INFO|ERROR)\]\s+(.+?)\s+\.{2,}\s+FAILURE/i)
    if (match) add(match[1].trim().split(/\s+/)[0])
  }

  return [...found]
}

const flattenModules = (modules: readonly MavenModule[]): MavenModule[] =>
  modules.flatMap((module) => [module, ...flattenModules(module.children ?? [])])

/**
 * 把失败 artifactId 映射为项目模块相对路径（用于 `-pl` 与模块选择）。
 * 找不到对应模块的（例如根聚合模块未出现在模块树中）会被忽略。
 */
export function resolveFailedModulePaths(
  artifactNames: readonly string[],
  modules: readonly MavenModule[],
  rootArtifactId?: string,
): string[] {
  const all = flattenModules(modules)
  const paths: string[] = []
  const seen = new Set<string>()
  for (const name of artifactNames) {
    const normalized = name.trim().toLowerCase()
    if (!normalized) continue
    const matched = all.find(
      (module) =>
        module.artifactId.toLowerCase() === normalized
        || module.relativePath.toLowerCase() === normalized
        || module.id.toLowerCase() === normalized,
    )
    const path = matched
      ? matched.relativePath
      : rootArtifactId && rootArtifactId.toLowerCase() === normalized
        ? ''
        : undefined
    if (path === undefined) continue
    const key = path.toLowerCase()
    if (seen.has(key)) continue
    seen.add(key)
    paths.push(path)
  }
  return paths
}

export function extractFailedModules(
  logs: readonly BuildLogEvent[],
  modules: readonly MavenModule[],
  rootArtifactId?: string,
): string[] {
  const artifacts = extractFailedModuleArtifacts(logs.map((event) => event.line))
  return resolveFailedModulePaths(artifacts, modules, rootArtifactId)
}
