import { nextTick } from 'vue'

const colors = {
  top: ['#18c8ff', '#2f6bff', '#5b3dff', '#19e0c4'],
  center: ['#087465', '#11a88c', '#65e0c2', '#e0fff7'],
}

export async function presentSuccessSweep(
  origin: HTMLElement | string | null,
  from: 'top' | 'center',
  announce: () => void,
  isCurrent: () => boolean,
) {
  let announced = false
  const reveal = () => {
    if (announced || !isCurrent()) return
    announced = true
    announce()
  }

  try {
    const button = typeof origin === 'string' ? document.querySelector<HTMLElement>(origin) : origin
    if (button?.isConnected) {
      const { SWEEP, sweepFrom, sweepPage } = await import('@/components/liquid-glass/glass-sweep')
      if (!isCurrent()) return
      if (button.isConnected) {
        let fallback: number | undefined
        const playing = sweepPage({
          ...sweepFrom(button, from),
          colors: colors[from],
          work: Promise.resolve(),
          change: () => {
            window.clearTimeout(fallback)
            reveal()
            return nextTick()
          },
        })
        if (playing) {
          // Keep the success notice available if the transition is interrupted before it turns.
          if (!announced) {
            const revealDeadline = SWEEP.gather + SWEEP.beat + SWEEP.snap + 500
            fallback = window.setTimeout(reveal, revealDeadline)
          }
          return
        }
      }
    }
  } catch {
    // The repository command has already completed successfully.
  }
  reveal()
}
