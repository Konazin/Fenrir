# Matriz de validação em VM

Execute dentro de cada VM, depois de instalar o daemon/serviço e o `.deb`:

```bash
./scripts/validate-vm-matrix.sh 4gib-2cpu 60
```

O script mede quatro fases: daemon sem UI, UI aberta, UI iniciada oculta e UI encerrada com daemon ativo. O TSV registra RSS, CPU, FDs, MemAvailable, swap, PSI, fila e frequência visual esperada. Depois execute manualmente Sober sem sessão, Safe, Balanced e — apenas quando permitido — Experimental, preenchendo o relatório correspondente.

A execução curta do ambiente de desenvolvimento está documentada em [`current-host.md`](current-host.md). Ela serve como ensaio do procedimento e não deve ser apresentada como resultado das VMs alvo.

Antes de aceitar um resultado, confirme RAM/CPUs da VM, resposta da bandeja, polling real nos logs/contador da UI, rollback, relatório, OOM e ausência de processos órfãos. Os Markdown versionados são planos/resultados pendentes: não afirmam medições que não foram executadas nas VMs reais.
