site_configuration = {
    'systems': [{
        'name': 'allocation',
        'hostnames': ['.*'],
        'partitions': [{
            'name': 'cpu',
            'scheduler': 'local',
            'launcher': 'srun',
            'environs': ['builtin']
        }]
    }]
}
