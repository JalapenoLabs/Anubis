/// <reference types="vite/client" />

interface ImportMetaEnv {
  /**
   * This build's name, which `anubisBuild()` in `vite.config.ts` stamps from
   * `package.json`'s version. Absent under the development server.
   */
  readonly ANUBIS_BUILD?: string
}
