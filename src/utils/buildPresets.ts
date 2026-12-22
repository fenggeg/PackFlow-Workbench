export interface BuildPreset {
  id: string
  label: string
  description: string
  value: string
}

/** 常用 Maven profile 预设 */
export const PROFILE_PRESETS: BuildPreset[] = [
  {id: 'profile-dev', label: 'dev', description: '开发环境', value: 'dev'},
  {id: 'profile-test', label: 'test', description: '测试环境', value: 'test'},
  {id: 'profile-prod', label: 'prod', description: '生产环境', value: 'prod'},
  {id: 'profile-local', label: 'local', description: '本地环境', value: 'local'},
]

/** 常用 Spring Boot / Maven 跳过类参数预设 */
export const EXTRA_ARG_PRESETS: BuildPreset[] = [
  {id: 'skip-docker', label: '跳过 Docker', description: '-DskipDocker', value: '-DskipDocker'},
  {id: 'skip-checkstyle', label: '跳过 Checkstyle', description: '-Dcheckstyle.skip=true', value: '-Dcheckstyle.skip=true'},
  {id: 'skip-spotbugs', label: '跳过 SpotBugs', description: '-Dspotbugs.skip=true', value: '-Dspotbugs.skip=true'},
  {id: 'skip-jacoco', label: '跳过覆盖率', description: '-Djacoco.skip=true', value: '-Djacoco.skip=true'},
  {
    id: 'skip-repackage',
    label: '跳过 Spring Boot 重打包',
    description: '-Dspring-boot.repackage.skip=true',
    value: '-Dspring-boot.repackage.skip=true',
  },
  {id: 'skip-javadoc', label: '跳过 Javadoc', description: '-Dmaven.javadoc.skip=true', value: '-Dmaven.javadoc.skip=true'},
  {id: 'skip-license', label: '跳过 License 检查', description: '-Dlicense.skip=true', value: '-Dlicense.skip=true'},
]

export const togglePresetValue = (values: readonly string[], value: string): string[] =>
  values.includes(value)
    ? values.filter((item) => item !== value)
    : [...values, value]
