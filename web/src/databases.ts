import { DatabaseIcon, StackIcon } from '@phosphor-icons/react'
import type { Kind } from './api'

export type Database = Exclude<Kind, 'app'>

/** The same versions and limits as the server. */
export const DATABASES = {
  postgres: {
    label: 'PostgreSQL',
    icon: DatabaseIcon,
    versions: ['18', '17', '16', '15', '14'],
    leastMemory: 256,
    variable: 'DATABASE_URL',
  },
  mysql: {
    label: 'MySQL',
    icon: DatabaseIcon,
    versions: ['9.7', '8.4'],
    leastMemory: 512,
    variable: 'DATABASE_URL',
  },
  mariadb: {
    label: 'MariaDB',
    icon: DatabaseIcon,
    versions: ['12.3', '11.8', '11.4', '10.11'],
    leastMemory: 256,
    variable: 'DATABASE_URL',
  },
  mongodb: {
    label: 'MongoDB',
    icon: DatabaseIcon,
    versions: ['9.0', '8.0', '7.0'],
    leastMemory: 512,
    variable: 'MONGODB_URI',
  },
  redis: {
    label: 'Redis',
    icon: StackIcon,
    versions: ['8', '7'],
    leastMemory: 64,
    variable: 'REDIS_URL',
  },
} satisfies Record<Database, unknown>
