# 2 GiB / 2 CPUs

Status: medição em VM real pendente. Rode `validate-vm-matrix.sh 2gib-2cpu`.

Esperado: Safe padrão, Balanced permitido, Experimental recusado pelo daemon, histórico visual 60, recomendação de UI oculta e alerta explícito de capacidade possivelmente insuficiente para Sober + desktop.

Preencher separadamente: Safe, Balanced, UI aberta, UI oculta, UI encerrada; RSS/CPU/FD/filas/polling/PSI/swap/OOM/tray/rollback/órfãos.

## Safe

Pendente: baseline, Sober sem sessão, sessão, término, rollback e relatório.

## Balanced

Pendente: simulação, baseline e relatório; confirmar zero escrita de cgroup.

## Experimental

Esperado e obrigatório: recusado pelo backend antes de iniciar.

## UI aberta / oculta / encerrada

Pendente: média/pico de RSS e CPU, FDs, polling real, estabilidade do histórico e tempo de resposta da bandeja. Após encerrar a UI, confirmar daemon/sessão vivos e ausência de filhos WebKit órfãos.

## Resultado do sistema

Pendente: MemAvailable mínimo, swap, PSI, OOM/OOM kill, scan médio/pico, fila média/pico, saída do Sober, rollback restaurado e relatório `sober-roblox`.
