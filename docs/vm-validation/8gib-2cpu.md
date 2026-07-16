# 8 GiB / 2 CPUs

Status: medição em VM real pendente. Rode `validate-vm-matrix.sh 8gib-2cpu`.

Esperado: Balanced padrão, teto de perfil 512 MiB mas primeiro teste ainda 256 MiB, histórico 300 e alerta de CPU limitada.

Preencher Safe/Balanced/Experimental e UI aberta/oculta/encerrada com todas as métricas da matriz.

## Safe

Pendente: baseline, Sober sem sessão, sessão, término, rollback e relatório.

## Balanced

Pendente: baseline recomendado, simulação, processos tardios e relatório específico.

## Experimental

Pendente: teste manual inicial de 256 MiB; uma rodada posterior pode avaliar até 512 MiB sem consumir reservas.

## UI aberta / oculta / encerrada

Pendente: média/pico de RSS e CPU, FDs, polling real, estabilidade do histórico, bandeja e órfãos. Confirmar daemon/sessão vivos após encerrar a UI.

## Resultado do sistema

Pendente: MemAvailable mínimo, swap, PSI, OOM/OOM kill, scan e fila média/pico, saída do Sober, rollback e relatório `sober-roblox`.
