# 4 GiB / 2 CPUs

Status: medição em VM real pendente. Rode `validate-vm-matrix.sh 4gib-2cpu`.

Esperado: Balanced padrão, Experimental manual até 256 MiB, histórico 150, UI oculta recomendada e alerta para scans/CPU em dois processadores.

Preencher separadamente: Safe, Balanced, Experimental, UI aberta, oculta e encerrada; overhead, PSI/swap/OOM, tray, rollback e órfãos.

## Safe

Pendente: baseline, Sober sem sessão, sessão, término, rollback e relatório.

## Balanced

Pendente: baseline recomendado, simulação, processos tardios e relatório específico.

## Experimental

Pendente: somente manual, com primeiro passo máximo de 256 MiB e confirmação de restauração.

## UI aberta / oculta / encerrada

Pendente: média/pico de RSS e CPU, FDs, polling real, estabilidade do histórico e tempo de resposta da bandeja. Após encerrar a UI, confirmar daemon/sessão vivos e ausência de filhos WebKit órfãos.

## Resultado do sistema

Pendente: MemAvailable mínimo, swap, PSI, OOM/OOM kill, scan médio/pico, fila média/pico, saída do Sober, rollback e relatório `sober-roblox`.
