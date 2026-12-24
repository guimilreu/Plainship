import { ramp } from './field'

const FLAME: [x: number, y: number, radius: number, heat: number][] = [
  [32, 53.5, 4.6, 1],
  [23.6, 53, 3.1, 0.78],
  [40.4, 53, 3.1, 0.78],
  [27.6, 60.5, 2.5, 0.6],
  [36.4, 60.5, 2.5, 0.6],
  [32, 66.5, 2.1, 0.4],
]

/** The ship takes the color of the text around it. */
export function Ship() {
  return (
    <svg viewBox="0 0 64 70" aria-hidden="true">
      <path
        fill="currentColor"
        fillRule="evenodd"
        d="M32 2C42.5 9.5 47 20.5 47 31.5c0 5.5-.9 10-2.3 13.6A3 3 0 0 1 41.900 47H22.100a3 3 0 0 1-2.800-1.900C17.900 41.500 17 37 17 31.500 17 20.500 21.500 9.500 32 2zM32 18.500a6.700 6.700 0 1 0 0 13.400 6.700 6.700 0 0 0 0-13.400z"
      />
      <path
        fill="currentColor"
        d="M14.200 30.500C8 33.300 4.500 39.500 4.500 47.500c0 2.400 2.500 3.600 4.400 2.300l7.700-5.300c-1.600-4.200-2.500-8.800-2.400-14zM49.800 30.500C56 33.300 59.500 39.500 59.500 47.500c0 2.400-2.500 3.600-4.400 2.300l-7.700-5.300c1.600-4.200 2.500-8.800 2.400-14z"
      />
      {FLAME.map(([x, y, radius, heat]) => (
        <circle key={`${x} ${y}`} cx={x} cy={y} r={radius} fill={ramp(heat)} />
      ))}
    </svg>
  )
}
