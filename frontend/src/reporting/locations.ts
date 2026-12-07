// Copyright © 2026 Jalapeno Labs

/** What a query value outside the kept parameters reads as, as on the server. */
const MASKED = '[redacted]'

/**
 * `target` (a path, its query, its fragment) as its path and its query with
 * every value masked but those of `kept`. The fragment is dropped.
 *
 * The kept parameters are the ones an application navigates with (a tab, a
 * filter), which reproduce a fault; every other value can be anything a link
 * carried, a reset token included. Names are compared decoded. The server
 * masks the same again with its own list, which is the one that counts.
 */
export function maskQuery(target: string, kept: readonly string[]): string {
  const [ withoutFragment ] = target.split('#')
  const separator = withoutFragment.indexOf('?')
  if (separator < 0) {
    return withoutFragment
  }

  const path = withoutFragment.slice(0, separator)
  const pairs: string[] = []
  for (const pair of withoutFragment.slice(separator + 1).split('&')) {
    if (!pair) {
      continue
    }
    const equals = pair.indexOf('=')
    if (equals < 0) {
      pairs.push(pair)
      continue
    }

    const name = pair.slice(0, equals)
    const value = kept.includes(decoded(name))
      ? pair.slice(equals + 1)
      : MASKED
    pairs.push(`${name}=${value}`)
  }

  if (!pairs.length) {
    return path
  }
  return `${path}?${pairs.join('&')}`
}

/** A query name as it was meant, or as written when it does not decode. */
function decoded(name: string) {
  try {
    return decodeURIComponent(name.replace(/\+/g, ' '))
  }
  catch {
    return name
  }
}

/**
 * The first of `routes` that `path` matches, segment by segment, where a
 * segment starting with `:` matches any one segment: `/contests/:slug` for
 * `/contests/spring-open`. A failed request is filed by its route, so a route
 * over many slugs is one fault rather than one per slug.
 */
export function routeOf(path: string, routes: readonly string[]): string | undefined {
  const segments = path.split('/')
  return routes.find((route) => {
    const pattern = route.split('/')
    if (pattern.length !== segments.length) {
      return false
    }
    return pattern.every((part, index) => part.startsWith(':') || part === segments[index])
  })
}
