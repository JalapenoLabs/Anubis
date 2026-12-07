// Copyright © 2026 Jalapeno Labs

/** What a query value outside the kept parameters reads as, as on the server. */
const MASKED = '[redacted]'

/**
 * `target` (a path, its query, its fragment) as its path and its query with
 * every value masked but those of `kept`. The fragment is dropped.
 *
 * - A kept parameter keeps its value as sent, unless the value is itself a
 *   URL with a query or a fragment: `next=/claim-invitation?token=..` keeps
 *   `/claim-invitation` alone, because the query it nests is no parameter the
 *   application navigates with.
 * - Every other value reads `[redacted]`, and so does a part with no `=` at
 *   all, which can be a token passed as the whole query.
 *
 * The kept parameters are the ones an application navigates with (a tab, a
 * filter), which reproduce a fault; every other value can be anything a link
 * carried, a reset token included. Names are compared decoded. The server
 * masks the same again with its own list, which is the one that counts;
 * `anubis/tests/fixtures/reporting/masking.json` holds the cases both run.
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
    const name = equals < 0
      ? pair
      : pair.slice(0, equals)
    if (!kept.includes(decoded(name) ?? name)) {
      pairs.push(equals < 0
        ? MASKED
        : `${name}=${MASKED}`)
      continue
    }
    if (equals < 0) {
      pairs.push(name)
      continue
    }

    const value = pair.slice(equals + 1)
    const decodedValue = decoded(value)
    if (decodedValue === undefined) {
      pairs.push(`${name}=${MASKED}`)
      continue
    }
    const [ nestedPath ] = decodedValue.split(/[?#]/)
    pairs.push(nestedPath === decodedValue
      ? `${name}=${value}`
      : `${name}=${encodeURIComponent(nestedPath)}`)
  }

  if (!pairs.length) {
    return path
  }
  return `${path}?${pairs.join('&')}`
}

/** A query name or value as it was meant, or nothing when it does not decode. */
function decoded(text: string) {
  try {
    return decodeURIComponent(text.replace(/\+/g, ' '))
  }
  catch {
    return undefined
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
