// Copyright © 2026 Jalapeno Labs

import type { ErrorReporter } from './createErrorReporter'
import type { ErrorInfo, ReactNode } from 'react'

// Core
import { Component } from 'react'

type Props = {
  reporter: ErrorReporter
  /**
   * What renders in place of the tree that failed. A function receives the
   * error and a `reset` that tries the tree again.
   */
  fallback: ReactNode | ((error: Error, reset: () => void) => ReactNode)
  children: ReactNode
}

type State = {
  error: Error | null
}

/**
 * Catches a render that failed below it, reports it, and shows `fallback`.
 *
 * A class because React offers error boundaries to classes alone. The report
 * carries React's component stack beside the error's own, which is the only
 * record of which component was rendering.
 */
export class ErrorReportingBoundary extends Component<Props, State> {
  state: State = { error: null }

  static getDerivedStateFromError(error: Error): State {
    return { error }
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    this.props.reporter.reportError(error, 'render', info.componentStack ?? undefined)
  }

  reset = () => {
    this.setState({ error: null })
  }

  render() {
    const { error } = this.state
    if (!error) {
      return this.props.children
    }

    if (typeof this.props.fallback === 'function') {
      return this.props.fallback(error, this.reset)
    }
    return this.props.fallback
  }
}
